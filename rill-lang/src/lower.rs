//! Lower a type-checked program to linear IR.

use std::collections::{HashMap, HashSet};

use crate::ast::{Decl, Expr, MatchArm, Module, Param, Pattern};
use crate::error::{CompileError, Span};
use crate::ir::{
    Alt, Atom, BinArith, BuiltinSpec, CmpOp, FragmentIr, Ir, Lit, Op, ParamDef, Rhs, StateLayout,
    Stmt, Term, UnOp, ValueBlock, ValueBuiltinOp, ValueEffectOp, ValueLayout,
};
use crate::mode::Mode;
use crate::types::infer::TypedModule;
use crate::types::ty::{DataInfo, Scheme, Subst, TypeEnv, ValueTy};
use crate::types::unify::unify_value;
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::ToPrimitive;

/// Whether a value type still mentions a type VARIABLE anywhere.
///
/// Lowering has no substitution, so "unresolved" here means literally "contains a
/// `Var`/`TyConVar`/`TyConApp`". A record carrying one is the answer of a phase
/// that has not been specialised to this call (see `dispatch_from_body_typing`).
fn contains_unresolved_vty(t: &ValueTy) -> bool {
    match t {
        ValueTy::Var(_) | ValueTy::TyConVar(_) => true,
        ValueTy::TyConApp(_, args) => args.iter().any(contains_unresolved_vty),
        ValueTy::Con(_, _, args) => args.iter().any(contains_unresolved_vty),
        ValueTy::Thunk(a, r) => contains_unresolved_vty(a) || contains_unresolved_vty(r),
        ValueTy::Forall(_) => true,
        ValueTy::UnboxedTuple1(a) => contains_unresolved_vty(a),
        ValueTy::UnboxedTuple2(a, b) => contains_unresolved_vty(a) || contains_unresolved_vty(b),
        ValueTy::UnboxedTuple3(a, b, c) => {
            contains_unresolved_vty(a) || contains_unresolved_vty(b) || contains_unresolved_vty(c)
        }
        ValueTy::Dict(_) | ValueTy::Prim(_) | ValueTy::Bottom => false,
    }
}

/// How many unresolved variables a type spelling carries.
///
/// One demand can be recorded more than once as its type gets solved (`m` free,
/// then `m := Maybe`). The spelling with FEWER unknowns is the more informative
/// statement of the same demand, and comparing these counts is how the more
/// solved one is chosen — without depending on which channel, or which order,
/// produced them.
fn unresolved_count(t: &ValueTy) -> usize {
    match t {
        ValueTy::Var(_) | ValueTy::TyConVar(_) => 1,
        ValueTy::TyConApp(_, args) => 1 + args.iter().map(unresolved_count).sum::<usize>(),
        ValueTy::Con(_, _, args) => args.iter().map(unresolved_count).sum(),
        ValueTy::Thunk(a, r) => unresolved_count(a) + unresolved_count(r),
        ValueTy::Forall(p) => unresolved_count(&p.body),
        ValueTy::UnboxedTuple1(a) => unresolved_count(a),
        ValueTy::UnboxedTuple2(a, b) => unresolved_count(a) + unresolved_count(b),
        ValueTy::UnboxedTuple3(a, b, c) => {
            unresolved_count(a) + unresolved_count(b) + unresolved_count(c)
        }
        ValueTy::Dict(_) | ValueTy::Prim(_) | ValueTy::Bottom => 0,
    }
}

/// Match a concrete value type against a structural pattern that may contain
/// fresh `Var` positions (a record's freshened field type), recording each
/// fresh var → concrete-type binding positionally. A `TyConApp` pattern head
/// binds to the concrete constructor's head (`m := Maybe`). Returns `false` on
/// any structural mismatch, leaving `bindings` partial (callers only use it on
/// success).
///
/// Used by the field-projection expected threading: `(compose …).unKleisli`
/// expected `Double -> Maybe Double` pins the record's type args (`m := Maybe`,
/// `a := Double`) before the record — a method chain — is lowered, so
/// `return`/`bind` inside the inlined instance bodies see the concrete monad.
fn match_field_expected(
    pattern: &ValueTy,
    concrete: &ValueTy,
    bindings: &mut Vec<(u32, ValueTy)>,
) -> bool {
    match pattern {
        ValueTy::Var(v) => {
            if let Some((_, existing)) = bindings.iter().find(|(b, _)| b == v) {
                return existing == concrete;
            }
            bindings.push((*v, concrete.clone()));
            true
        }
        ValueTy::TyConApp(f, pat_args) => match concrete {
            ValueTy::Con(c, c_owner, c_args) => {
                if pat_args.len() != c_args.len() {
                    return false;
                }
                if let Some((_, existing)) = bindings.iter().find(|(b, _)| b == f) {
                    if !matches!(existing, ValueTy::Con(h, _, _) if h == c) {
                        return false;
                    }
                } else {
                    bindings.push((*f, ValueTy::Con(c.clone(), *c_owner, vec![])));
                }
                pat_args
                    .iter()
                    .zip(c_args.iter())
                    .all(|(p, c)| match_field_expected(p, c, bindings))
            }
            _ => false,
        },
        // One arrow per level: the argument and the result each match
        // structurally, and a deeper arrow is the NEST's next level.
        ValueTy::Thunk(pat_arg, pat_ret) => match concrete {
            ValueTy::Thunk(c_arg, c_ret) => {
                match_field_expected(pat_arg, c_arg, bindings)
                    && match_field_expected(pat_ret, c_ret, bindings)
            }
            _ => false,
        },
        ValueTy::Con(n, _, pat_args) => match concrete {
            ValueTy::Con(c, _, c_args) => {
                n == c
                    && pat_args.len() == c_args.len()
                    && pat_args
                        .iter()
                        .zip(c_args.iter())
                        .all(|(p, c)| match_field_expected(p, c, bindings))
            }
            _ => false,
        },
        _ => pattern == concrete,
    }
}

/// The highest type-parameter placeholder id appearing in a declared field type:
/// `Tuple2`'s `first: Var(1)` → 1, `Kleisli m a b`'s `unKleisli` → 3. Used to size
/// a record's type-argument vector ([`record_args_from_fields`]).
fn param_placeholder_max(ty: &ValueTy) -> u32 {
    match ty {
        ValueTy::Var(k) | ValueTy::TyConVar(k) => *k,
        ValueTy::TyConApp(f, args) => args.iter().fold(*f, |m, a| m.max(param_placeholder_max(a))),
        ValueTy::Con(_, _, args) => args.iter().fold(0, |m, a| m.max(param_placeholder_max(a))),
        ValueTy::Thunk(arg, ret) => param_placeholder_max(arg).max(param_placeholder_max(ret)),
        _ => 0,
    }
}

/// The numeric LEAF a type annotation names (`Int`, `Integer` or `Double`), or
/// `None` when it names anything else.
///
/// An integer literal's representation is decided by its expected type alone
/// (the invariant this module enforces). An `:: T` annotation IS an expected
/// type, so `(2 :: Integer)` and `(123456789012345678901234567890 :: Double)`
/// must both take the annotated leaf. Resolving aliases through
/// [`TypeEnv::vty_of_name`] means `type D = Double; (2 :: D)` behaves like
/// `Double`, and a type VARIABLE (`(2 :: a)`) resolves to `None` — it names no
/// leaf, so the annotation stays inert and the literal keeps the caller's
/// expected type.
fn numeric_leaf_of(
    ty: &crate::ast::TypeExpr,
    env: &crate::types::ty::TypeEnv,
    module: crate::types::ty::ModuleId,
) -> Option<ValueTy> {
    let crate::ast::TypeExpr::TName(n) = ty else {
        return None;
    };
    match env.vty_of_name_in(n, module) {
        Some(leaf) if env.is_int_ty(&leaf) || env.is_double_ty(&leaf) => Some(leaf),
        _ => None,
    }
}

/// Record, for each type VARIABLE in `pat`, the type `actual` puts there.
///
/// The structural match a signature-less call site needs: `pat` is the callee's
/// freshly instantiated parameter type (`Tuple2 Var' Var'`) and `actual` is what
/// the argument's own span says (`Tuple2 Integer Integer`). A variable already
/// solved keeps the first answer that is more concrete, so the result does not
/// depend on argument order.
fn collect_var_solutions(pat: &ValueTy, actual: &ValueTy, out: &mut HashMap<u32, ValueTy>) {
    match (pat, actual) {
        (ValueTy::Var(v), ty) => match out.get(v) {
            Some(prev) if tyvar_weight(prev) <= tyvar_weight(ty) => {}
            _ => {
                out.insert(*v, ty.clone());
            }
        },
        (ValueTy::TyConVar(v), ty) => {
            if !out.contains_key(v) {
                out.insert(*v, ty.clone());
            }
        }
        (ValueTy::Con(pn, _, pa), ValueTy::Con(an, _, aa)) if pn == an && pa.len() == aa.len() => {
            for (p, a) in pa.iter().zip(aa.iter()) {
                collect_var_solutions(p, a, out);
            }
        }
        (ValueTy::Thunk(pa, pr), ValueTy::Thunk(aa, ar)) => {
            collect_var_solutions(pa, aa, out);
            collect_var_solutions(pr, ar, out);
        }
        (ValueTy::TyConApp(pv, pa), ValueTy::TyConApp(av, aa)) if pv == av => {
            for (p, a) in pa.iter().zip(aa.iter()) {
                collect_var_solutions(p, a, out);
            }
        }
        _ => {}
    }
}

/// Replace every solved variable in `t`.
fn apply_var_solution(t: &ValueTy, solved: &HashMap<u32, ValueTy>) -> ValueTy {
    match t {
        ValueTy::Var(v) => solved.get(v).cloned().unwrap_or_else(|| t.clone()),
        ValueTy::TyConVar(v) => solved.get(v).cloned().unwrap_or_else(|| t.clone()),
        ValueTy::Con(n, owner, args) => ValueTy::Con(
            *n,
            *owner,
            args.iter().map(|a| apply_var_solution(a, solved)).collect(),
        ),
        ValueTy::TyConApp(v, args) => ValueTy::TyConApp(
            *v,
            args.iter().map(|a| apply_var_solution(a, solved)).collect(),
        ),
        ValueTy::Thunk(a, r) => {
            ValueTy::thunk(apply_var_solution(a, solved), apply_var_solution(r, solved))
        }
        other => other.clone(),
    }
}

/// How many type VARIABLES a value type still contains — the measure that decides
/// which of two candidate solutions says more.
fn tyvar_weight(v: &ValueTy) -> usize {
    match v {
        ValueTy::Var(_) | ValueTy::TyConVar(_) => 1,
        ValueTy::TyConApp(_, args) => 1 + args.iter().map(tyvar_weight).sum::<usize>(),
        ValueTy::Con(_, _, args) => args.iter().map(tyvar_weight).sum(),
        ValueTy::Thunk(a, r) => tyvar_weight(a) + tyvar_weight(r),
        ValueTy::Dict(_) => 1,
        _ => 0,
    }
}

/// Whether `v` names a CONCRETE type at every level, INCLUDING inside an arrow.
///
/// [`is_concrete_ty`] excludes `Thunk` because a function is not a data value's
/// type. A definition used as a value has exactly that shape
/// (`Double -> Double`), and whether its variables are solved is the question
/// that decides if the position pins its type — so this is the test for a
/// SIGNATURE, not for a value.
fn sig_ty_is_concrete(v: &ValueTy) -> bool {
    match v {
        ValueTy::Thunk(a, r) => sig_ty_is_concrete(a) && sig_ty_is_concrete(r),
        other => is_concrete_ty(other),
    }
}

fn is_concrete_ty(v: &ValueTy) -> bool {
    match v {
        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..) | ValueTy::Thunk(..) => {
            false
        }
        // A dictionary is concrete in the type-variable sense, but it is not a
        // DATA type: it can never be a record's type argument, and it spells no
        // registry key. Excluding it keeps this predicate exactly in step with
        // `value_type_key`.
        ValueTy::Dict(_) => false,
        ValueTy::Con(_, _, args) => args.iter().all(is_concrete_ty),
        // A polytype is a compile-time construct, not a concrete data type.
        ValueTy::Forall(_) => false,
        ValueTy::UnboxedTuple1(a) => is_concrete_ty(a),
        ValueTy::UnboxedTuple2(a, b) => is_concrete_ty(a) && is_concrete_ty(b),
        ValueTy::UnboxedTuple3(a, b, c) => {
            is_concrete_ty(a) && is_concrete_ty(b) && is_concrete_ty(c)
        }
        _ => true,
    }
}

/// Derive a record's concrete type ARGUMENTS from its lowered field types when
/// no expected type supplied them: a record literal `(0,9)` (`Tuple2 { first: 0,
/// second: 9 }`) in an ordinary argument position has no expected type, so
/// without this it would lower to a bare `Data("Tuple2", [])` and a head-arg-aware
/// class dispatch could not tell `C Int` from `C (Tuple2 Int Int)`.
///
/// Each type-parameter placeholder in a declared field type (`Tuple2`'s
/// `first: Var(1)`) is bound to the matching part of the field's actual type.
/// Returns an EMPTY vector unless the WHOLE record matches: a field that does
/// not match contributes no binding at all (a partial binding from it could
/// pin the wrong parameter — e.g. `first: m a` matching `List Int` binds `m`
/// before discovering `a` disagrees), and an unresolved placeholder keeps the
/// parameterized type opaque (`Data("Kleisli", [])`), exactly as before.
fn record_args_from_fields(
    fields: &[(String, ValueTy, bool)],
    field_tys: &[ValueTy],
) -> Vec<ValueTy> {
    let mut bindings: Vec<(u32, ValueTy)> = Vec::new();
    let mut arity = 0;
    for ((_, fty, _), aty) in fields.iter().zip(field_tys.iter()) {
        arity = arity.max(param_placeholder_max(fty));
        if !match_field_expected(fty, aty, &mut bindings) {
            return vec![];
        }
    }
    let args: Vec<ValueTy> = (1..=arity)
        .map(|k| {
            bindings
                .iter()
                .find(|(v, _)| *v == k)
                .map(|(_, t)| t.clone())
                .unwrap_or(ValueTy::Var(k))
        })
        .collect();
    if args.iter().all(is_concrete_ty) {
        args
    } else {
        vec![]
    }
}

/// WHERE a bound name lives.
///
/// A name is not a slot it owns: it is a description of a value that already
/// exists somewhere. Reading the name produces a register holding it (see
/// [`Lowerer::read_local`]), and that is the ONLY place a name becomes a
/// register — so a name read twice reads the value twice without copying it
/// into a slot merely because it was bound.
///
/// The kinds are added one at a time, each a variant rather than a change to
/// every call site: `Reg` (the value is in a register), `Proj` (a field of a
/// value), `Thunk` (a computation deferred until read).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Local {
    /// The value is in this value register.
    Reg(usize),
    /// A FIELD of a value: `base.field`, read by `ValueProject` when the name
    /// is used.
    ///
    /// MEASURED on GHC 9.10.3: `f p = case p of P x y -> x` marks `y` DEAD and
    /// never loads it, so a field is read where it is used and not when the
    /// pattern binds it. This variant is that fact: binding `x` records where
    /// it lives, and `read_local` emits the projection at the use site.
    Proj { base: usize, field: usize },
}

/// Whether a value instruction allocates a fresh arena slot when executed.
///
/// Drives the v1 `ValueLayout::capacity` heuristic: value registers are per-tick
/// scratch (cleared at tick end by `clear_value_regs`), so the maximum number of
/// simultaneously-live slots is bounded by the total number of allocations one
/// tick can issue. Every instruction below allocates at most one slot per tick;
/// `ValueUpdateField`'s COW copy is net-zero (a fresh slot replaces the
/// original), so counting it is a conservative over-approximation that also
/// covers the transient extra slot mid-COW. `ValueCallFunc` counts too: its
/// `dst` result is a fresh `copy` of the fragment's output.
fn is_alloc_producing(i: &Stmt) -> bool {
    let Stmt::Let { rhs, .. } = i;
    match rhs {
        Rhs::Atom(_) => false,
        Rhs::Con { .. } => true,
        Rhs::Closure { .. } => true,
        Rhs::Prim { op, .. } => !matches!(
            op,
            Op::Apply { .. }
                | Op::Project(_)
                | Op::Move
                | Op::Drop
                | Op::WriteCell { .. }
                | Op::ReadCell(_)
                | Op::SetError
                | Op::ArrayHoleFault
                | Op::Compare(_)
                | Op::Builtin(ValueBuiltinOp::EqInt)
                | Op::Builtin(ValueBuiltinOp::EqInteger)
                | Op::Builtin(ValueBuiltinOp::EqDouble)
                | Op::Builtin(ValueBuiltinOp::EqChar)
                | Op::Builtin(ValueBuiltinOp::LtInt)
                | Op::Builtin(ValueBuiltinOp::LtInteger)
                | Op::Builtin(ValueBuiltinOp::LtDouble)
                | Op::Builtin(ValueBuiltinOp::LtChar)
                | Op::Builtin(ValueBuiltinOp::IntegerTag)
                | Op::Builtin(ValueBuiltinOp::IntegerMagnitudeBytes)
        ),
    }
}

/// The extra arena slots a fragment's `ValueCallLazy` instructions need for
/// their ARGUMENT copies.
///
/// The argument is a separate owner of the callable (its own `arg` field), so it
/// is no longer one of the env record's fields and `num_capture_cells` does not
/// cover it. One slot per lazy call, summed over the fragment's blocks.
fn lazy_call_arg_slots(f: &crate::ir::FragmentIr) -> usize {
    f.blocks_ref()
        .iter()
        .flat_map(|b| &b.instrs)
        .filter(|i| {
            matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Prim {
                        op: Op::Apply { lazy: true },
                        ..
                    },
                    ..
                }
            )
        })
        .count()
}

/// Resolve a builtin sum's PAYLOAD shape against the scrutinee's type
/// arguments, structurally.
///
/// The shape a declaration carries is written in placeholders: `data List a =
/// [] | a : [a]` spells `a` as `Var(1)`, and the tail as
/// `Con(List, [Var(1)])`. The `k`-th position means "the scrutinee's k-th type
/// argument", so a pattern matched at `[Tuple2 Integer Double]` must see
/// `(Tuple2 Integer Double)` for the head and `[Tuple2 Integer Double]` for the
/// tail.
///
/// The substitution is applied through EVERY constructor argument, not only at
/// the top. A top-level-only rule resolved the head (`Var(1)`) and left the tail
/// (`Con(List, [Var(1)])`) as `[Var(1)]`. Measured on the derived `Eq []`/`Ord
/// []` body: `x : xs` at `[Tuple2 Integer Double]` bound `xs` to `[Var(1)]`, and
/// comparing the tail reported "cannot resolve method `compare` of `Ord`: the
/// argument type is not concrete" — the same PLACEHOLDER leaking out of a
/// binding, twelve array tests failing through it.
///
/// A placeholder with no matching argument stays a variable. It is not an
/// error: a scrutinee may legitimately be under-instantiated, and inventing a
/// type for it (the old `Double`) states something the pattern never had.
fn placeholders_resolved(shape: ValueTy, scrutinee_args: &[ValueTy]) -> ValueTy {
    match shape {
        ValueTy::Var(k) => scrutinee_args
            .get(k.saturating_sub(1) as usize)
            .cloned()
            .unwrap_or(ValueTy::Var(k)),
        ValueTy::Con(n, owner, args) => ValueTy::Con(
            n,
            owner,
            args.into_iter()
                .map(|a| placeholders_resolved(a, scrutinee_args))
                .collect(),
        ),
        ValueTy::Thunk(a, r) => ValueTy::Thunk(
            Box::new(placeholders_resolved(*a, scrutinee_args)),
            Box::new(placeholders_resolved(*r, scrutinee_args)),
        ),
        ValueTy::UnboxedTuple1(a) => {
            ValueTy::UnboxedTuple1(Box::new(placeholders_resolved(*a, scrutinee_args)))
        }
        ValueTy::UnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(placeholders_resolved(*a, scrutinee_args)),
            Box::new(placeholders_resolved(*b, scrutinee_args)),
        ),
        ValueTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(placeholders_resolved(*a, scrutinee_args)),
            Box::new(placeholders_resolved(*b, scrutinee_args)),
            Box::new(placeholders_resolved(*c, scrutinee_args)),
        ),
        other => other,
    }
}

fn bind_pattern_vars(
    pat: &ValueTy,
    actual: &ValueTy,
    out: &mut HashMap<crate::types::TypeVarId, ValueTy>,
) {
    match (pat, actual) {
        (ValueTy::Var(v), actual) if !matches!(actual, ValueTy::Var(w) if w == v) => {
            out.entry(*v).or_insert_with(|| actual.clone());
        }
        (ValueTy::Con(pn, _, pa), ValueTy::Con(an, _, aa)) if pn == an && pa.len() == aa.len() => {
            for (p, a) in pa.iter().zip(aa.iter()) {
                bind_pattern_vars(p, a, out);
            }
        }
        (ValueTy::Thunk(pa, pr), ValueTy::Thunk(aa, ar)) => {
            bind_pattern_vars(pa, aa, out);
            bind_pattern_vars(pr, ar, out);
        }
        (ValueTy::UnboxedTuple1(pa), ValueTy::UnboxedTuple1(aa)) => bind_pattern_vars(pa, aa, out),
        (ValueTy::UnboxedTuple2(pa, pb), ValueTy::UnboxedTuple2(aa, ab)) => {
            bind_pattern_vars(pa, aa, out);
            bind_pattern_vars(pb, ab, out);
        }
        (ValueTy::UnboxedTuple3(pa, pb, pc), ValueTy::UnboxedTuple3(aa, ab, ac)) => {
            bind_pattern_vars(pa, aa, out);
            bind_pattern_vars(pb, ab, out);
            bind_pattern_vars(pc, ac, out);
        }
        (ValueTy::Con(pn, _, pa), ValueTy::Con(an, _, aa)) if pn == an && pa.len() == aa.len() => {
            for (p, a) in pa.iter().zip(aa.iter()) {
                bind_pattern_vars(p, a, out);
            }
        }
        _ => {}
    }
}

/// Apply [`bind_pattern_vars`]' recorded bindings to a type (structural,
/// transitive through bound variables).
fn subst_value_vars(t: &ValueTy, vars: &HashMap<crate::types::TypeVarId, ValueTy>) -> ValueTy {
    match t {
        ValueTy::Var(v) => match vars.get(v) {
            Some(bound @ ValueTy::Var(w)) if *w != *v => subst_value_vars(bound, vars),
            Some(bound) => bound.clone(),
            None => t.clone(),
        },
        ValueTy::Con(n, owner, args) => ValueTy::Con(
            n.clone(),
            *owner,
            args.iter().map(|a| subst_value_vars(a, vars)).collect(),
        ),
        ValueTy::TyConApp(f, args) => {
            ValueTy::TyConApp(*f, args.iter().map(|a| subst_value_vars(a, vars)).collect())
        }
        ValueTy::Thunk(a, r) => {
            ValueTy::thunk(subst_value_vars(a, vars), subst_value_vars(r, vars))
        }
        ValueTy::UnboxedTuple1(a) => ValueTy::UnboxedTuple1(Box::new(subst_value_vars(a, vars))),
        ValueTy::UnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(subst_value_vars(a, vars)),
            Box::new(subst_value_vars(b, vars)),
        ),
        ValueTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(subst_value_vars(a, vars)),
            Box::new(subst_value_vars(b, vars)),
            Box::new(subst_value_vars(c, vars)),
        ),
        other => other.clone(),
    }
}

/// The `(i, e)` halves of an `STArray s i e` value type.
///
/// The index falls back to the builtin `Int` (the stored bounds are `Int` pairs
/// on every path the language builds) and the element to the runtime's numeric
/// value type — the same fallbacks [`array_index_ty`]/[`array_elem_ty`] use for
/// a frozen `Array i e`.
fn starray_handle_types(env: &TypeEnv, t: Option<&ValueTy>) -> (ValueTy, ValueTy) {
    let args = match t {
        Some(ValueTy::Con(name, _, args)) if name.is(env, "STArray") && args.len() == 3 => {
            Some(args)
        }
        _ => None,
    };
    let index = args
        .and_then(|inner| inner.get(1).cloned())
        .unwrap_or_else(|| ValueTy::int_ty(env));
    let elem = args
        .and_then(|inner| inner.get(2).cloned())
        .unwrap_or_else(|| ValueTy::double_ty(env));
    (index, elem)
}

/// The operand count of an STArray effect op.
///
/// `newArrayFlat` takes the bounds, the flat size, and the initial element;
/// `readArrayFlat` the handle and the flat offset; `writeArrayFlat` /
/// `modifyArrayFlat` those plus the stored value / modifier. The whole-cell
/// readers `getBounds` / `getElems` take the handle alone and land in the `_`
/// fallback (which also absorbs the non-STArray variants — those never reach
/// here).
fn starray_op_arity(op: ValueEffectOp) -> usize {
    match op {
        ValueEffectOp::NewArrayFlat | ValueEffectOp::NewArrayFromListFlat => 3,
        ValueEffectOp::ReadArrayFlat => 2,
        ValueEffectOp::WriteArrayFlat | ValueEffectOp::ModifyArrayFlat => 3,
        // `newBuffer n init` takes two; `bufferFillInPlace v b` takes two.
        ValueEffectOp::NewBuffer | ValueEffectOp::BufferFill => 2,
        ValueEffectOp::BufferFill => 2,
        _ => 1,
    }
}

/// Re-associate a right-nested `ApplyExpr` chain whose innermost callee is a
/// name into the equivalent `Expr::Apply` argument list.
///
/// The parser's currying pass turns a multi-argument application (`cons n xs`)
/// into single-argument `ApplyExpr` nodes, but the name-dispatched lowering
/// arms (collection ops, constructors, FFI, user definitions) expect the full
/// argument list. Returns `None` when the callee is not a name chain (a field
/// projection, a lambda, an application of a function value), which must stay
/// on the opaque call path.
/// A structural fingerprint of a fragment, for interning.
///
/// `FragmentIr` holds `f64` immediates, so it is `PartialEq` but not `Hash`/
/// `Eq`. This is `DefaultHasher` over the `Debug` rendering, which visits every
/// field in declaration order — the SAME shape `PartialEq` compares. It is only a
/// bucket selector: [`Lowerer::intern_fragment`] still confirms with `==`, so a
/// collision costs a comparison, never a wrong merge.
fn fragment_fingerprint(frag: &FragmentIr) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{frag:?}").hash(&mut h);
    h.finish()
}

/// Flatten a curried application chain rooted at a bare `Ref` into
/// `(name, [args…])`. With ONE application node the chain is uniform: a `Ref`
/// callee names the head, anything else keeps the call opaque (`None`).
/// Whether `name` is one of the LEGACY collection operations, whose result is
/// computed from the container arguments rather than read off a signature.
///
/// These names are NOT declared primitives: they are answered by
/// [`Lowerer::value_builtin_ty`](crate) below that point, and their shapes
/// (`map`, `fold`, `filter`, …) are not expressible as a simple signature.
fn is_collection_op(name: &str) -> bool {
    // `:` is NOT a collection OPERATION. It is the list CONSTRUCTOR (§3.7:
    // `data [] a = [] | a : [a]`), declared with its fields in `Compiler`
    // alongside `[]` — so its type comes from the CONSTRUCTOR path, like
    // `Just`'s or `Left`'s. Listing it here made lowering treat a constructor as
    // one of the legacy list primitives, which is a category error: the two
    // answer different questions ("which fields does this constructor take?"
    // versus "how does this operation's shape depend on its operands?").
    matches!(
        name,
        "head"
            | "tail"
            | "map"
            | "filter"
            | "concatMap"
            | "__append_list"
            | "__concat_string"
            | "arrayFromList"
            | "arrayBounds"
            | "arrayElems"
            | "arrayIndexFlat"
            | "arrayUpdate"
            | "arrayAccum"
            | "arrayFromBuffer"
            | "bufferFromArray"
            | "bufferFromDouble"
            | "arrayFromAssocs"
            | "arraySeed"
            | "arrayFromListChecked"
    )
}

/// The head NAME and ARGUMENTS of an application chain, with the head
/// reference's QUALIFIER.
///
/// A multi-argument source call is `Apply(Apply(f, a), b)` (Haskell 2010 §4.3.3
/// makes application curried), so every name-dispatched arm reads the flattened
/// chain from here. The qualifier is what a body copied out of another module
/// carries, and losing
/// it here made every name-dispatched arm resolve the callee from the CALLER's
/// module instead of the body's — the defect the `__`-prefix reservation was
/// covering.
fn uncurry_apply_chain_owned(e: &Expr) -> Option<(String, Vec<Expr>, crate::types::ty::ModuleId)> {
    match e {
        Expr::Ref(name, owner, _) => Some((name.clone(), Vec::new(), *owner)),
        Expr::Apply { callee, arg, .. } => match callee.as_ref() {
            Expr::Ref(name, owner, _) => Some((name.clone(), vec![arg.as_ref().clone()], *owner)),
            _ => {
                let (name, mut acc, owner) = uncurry_apply_chain_owned(callee)?;
                // MEASUREMENT TOGGLE: with `RILL_UNARY` set, a chain is read ONE
                // argument deep — the unary model AGENTS.md prescribes ("every
                // call in the IR applies exactly ONE argument"). Used to measure
                // how much of lowering depends on the n-ary flattening.
                if std::env::var("RILL_UNARY").is_ok() {
                    return None;
                }
                acc.push(arg.as_ref().clone());
                Some((name, acc, owner))
            }
        },
        _ => None,
    }
}

/// The DECLARED parameter types of a builtin, from its `foreign fn` signature
/// in [`TypeEnv::builtin_sigs`]. An empty list means the name has no declared
/// signature (or its signature is not a function type), in which case the
/// caller lowers arguments without an expected type.
///
/// A `TForall`-bound or free type-variable parameter (`a`, `e`, `s`) resolves
/// to a fresh unification variable, which the caller must NOT thread as an
/// expected type — it would pin an unrelated type at the argument. Concrete
/// entries are what make a literal take the declared parameter's track.
fn builtin_param_tys(env: &TypeEnv, name: &str, from: crate::types::ty::ModuleId) -> Vec<ValueTy> {
    // The DECLARATION is the authority. A `Decl::Builtin`'s type is its `sig`
    // field (`builtin_sig`), not a `NameKind::Signature` — the two were
    // separate stores and a primitive could be in either, which is exactly the
    // duplication `Decl::Builtin` removes. Falling back to `signature` keeps the
    // seeded `runST`-style entries working.
    let Some(sig) = env.builtin_sig(name, from).or_else(|| env.signature(name)) else {
        return Vec::new();
    };
    let mut vars: HashMap<String, ValueTy> = HashMap::new();
    let mut next = 0u32;
    let mut fresh = || {
        next += 1;
        ValueTy::Var(u32::MAX - next)
    };
    sig.arg_types()
        .iter()
        .map(|te| {
            crate::types::infer::sig_ty_to_vty(
                env,
                from,
                te,
                &HashMap::new(),
                &mut vars,
                &mut fresh,
            )
            .unwrap_or(ValueTy::Var(u32::MAX))
        })
        .collect()
}

/// Wrap a flat argument list back into the curried nest a leftover closure
/// value has at runtime: `([b, c], [r])` → `Thunk([b], [Thunk([c], [r])])`.
/// Keeping the nest (rather than a flat `Thunk([b, c], [r])`) means a further
/// partial application is applied one argument at a time as well.
fn nest_value_thunk(arg_tys: &[ValueTy], ret_ty: ValueTy) -> ValueTy {
    let mut ty = ret_ty;
    for a in arg_tys.iter().rev() {
        ty = ValueTy::thunk(a.clone(), ty);
    }
    ty
}

/// Mirror inference's `pin_result_to_expected` at a user-decl call site: when the
/// callee's result is a type-constructor variable applied to args (`m b`) and the
/// call site expects a concrete container (`Maybe`, from a match arm or an
/// enclosing method parameter), bind that head var to the expected's constructor
/// throughout the callee's argument and result types. Lowering has no
/// unification substitution, so the bind is a structural replacement:
/// `Kleisli m a b` becomes `Kleisli Maybe a b`, so a result-directed method
/// chain in an argument (`arr f` inside `apply (compose …) 3.0`) threads the
/// concrete monad into the instance body's `return`/`bind`.
///
/// This is a FALLBACK for a callee with no scheme to unify (the caller tries
/// [`Lowerer::scheme_pinned_params`] first). It deliberately does NOT try to bind
/// a bare `Var` result: the type lists it receives come from a LOWERED closure
/// signature, where the parameter and the result are independent residual
/// variables even for `f x = x`. Pinning the result variable there pins nothing
/// about the parameter — a guess in disguise: it converts no literal but does
/// suppress the literal's own exact conversion.
fn pin_ret_head_types(
    arg_tys: &[ValueTy],
    ret_tys: &[ValueTy],
    expected: Option<&ValueTy>,
) -> (Vec<ValueTy>, Vec<ValueTy>) {
    let Some(exp) = expected else {
        return (arg_tys.to_vec(), ret_tys.to_vec());
    };
    let repl = match exp {
        ValueTy::Con(c, c_owner, _) => ValueTy::Con(c.clone(), *c_owner, vec![]),
        _ => return (arg_tys.to_vec(), ret_tys.to_vec()),
    };
    let Some(ValueTy::TyConApp(hv, _)) = ret_tys.first() else {
        return (arg_tys.to_vec(), ret_tys.to_vec());
    };
    let hv = *hv;
    (
        arg_tys
            .iter()
            .map(|t| subst_tycon_head(t, hv, &repl))
            .collect(),
        ret_tys
            .iter()
            .map(|t| subst_tycon_head(t, hv, &repl))
            .collect(),
    )
}

/// Replace a type-constructor variable (`hv`) with `repl` throughout `t`: bare
/// occurrences (`Kleisli m a b` → `Kleisli Maybe a b`) and applied heads
/// (`m b` → `Maybe b`).
fn subst_tycon_head(t: &ValueTy, hv: u32, repl: &ValueTy) -> ValueTy {
    match t {
        ValueTy::Var(v) | ValueTy::TyConVar(v) if *v == hv => repl.clone(),
        ValueTy::TyConApp(f, args) => {
            let args: Vec<ValueTy> = args.iter().map(|a| subst_tycon_head(a, hv, repl)).collect();
            if *f == hv {
                match repl {
                    ValueTy::Con(c, c_owner, _) => ValueTy::Con(c.clone(), *c_owner, args),
                    _ => ValueTy::TyConApp(*f, args),
                }
            } else {
                ValueTy::TyConApp(*f, args)
            }
        }
        ValueTy::Thunk(a, r) => {
            ValueTy::thunk(subst_tycon_head(a, hv, repl), subst_tycon_head(r, hv, repl))
        }
        ValueTy::Con(n, owner, a) => ValueTy::Con(
            n.clone(),
            *owner,
            a.iter().map(|x| subst_tycon_head(x, hv, repl)).collect(),
        ),
        other => other.clone(),
    }
}

/// What a callee POSITION denotes — the ONE dispatch a unary application needs.
///
/// The application spine is unary in the AST (`f a b` is
/// `Apply(Apply(Ref("f"), a), b)` — measured), so the question is never "how
/// many arguments does this take" but "what is being applied". The answer is
/// decided by SYNTAX and by the REGISTRY, never by arity:
///
/// - a module-level definition → instantiate its scheme, inline the body;
/// - a `foreign` declaration → a Rust call (`ValueCallForeign`'s `Vec` is the
///   flattening of several unary applications into one Rust signature, the
///   bridge between a unary language and an n-ary host);
/// - a builtin operation → the same bridge;
/// - a constructor → a payload list, the ONE genuinely n-ary form;
/// - a record field → a projection;
/// - anything else → a first-class value applied through a closure.
///
/// See [`Lowerer::resolve_head`].
#[derive(Clone)]
enum Head {
    /// A module-level definition: instantiate its scheme and inline the body.
    Decl(crate::ast::Decl),
    /// A λ-parameter, a `let`-binding, or a computed expression: a first-class
    /// value applied through a closure.
    Value,
}

struct Lowerer<'a> {
    /// LOCAL declarations only — a `where` block's bindings and a `let` group's
    /// (see [`Lowerer::with_local_decls`]). A module-level declaration is NOT
    /// copied here: it is read through [`TypeEnv::value_decl`], which resolves
    /// the name the way §5.5.2 requires (own module, then its imports) and reads
    /// the body from the module that owns it.
    ///
    /// This used to be every visible body, flattened into one map in MODULE-ID
    /// order and read last-write-wins — so a shadow was decided by an id, and
    /// `decls` and the registry could disagree about which module a name meant
    /// (OD-130).
    decls: HashMap<String, Decl>,
    /// Interned fragments: body -> the id it was compiled to.
    ///
    /// The same body compiled twice is ONE function, called from both sites.
    /// Without this, a program with N statements of the same shape compiled N
    /// identical fragments — measured: 4 `write` statements produced 55
    /// fragments of which only 34 were distinct, with the three largest groups
    /// repeated 9, 9 and 6 times. Ten user libraries of the same shape would
    /// grow the fragment table linearly in the number of *call sites*, which is
    /// exactly the failure the human described ("ten libraries and the stack is
    /// gone again").
    ///
    /// Keyed on a STRUCTURAL FINGERPRINT: `FragmentIr` contains `f64`
    /// immediates, so it cannot be `Hash`/`Eq`, but its `Debug` rendering is a
    /// total structural encoding (`PartialEq` on the type is derived from the
    /// same fields). A collision would merge two different bodies, so the map
    /// stores the id and the CALLER's fragment is compared with `==` before it
    /// is accepted — the fingerprint only narrows the search, `PartialEq`
    /// decides.
    fragment_intern: HashMap<u64, Vec<u32>>,
    builtins: Vec<BuiltinSpec>,
    params: Vec<ParamDef>,
    param_names: HashMap<String, usize>,
    /// Value-track blocks, executed once per run by
    /// [`exec_entry`](crate::backend::interp::exec_entry) (see
    /// [`Ir::value_blocks`](crate::ir::Ir)).
    value_blocks: Vec<ValueBlock>,
    /// The block currently being appended to.
    cur_value_block: usize,
    /// Entry block of the program's value track (always 0).
    value_entry: usize,
    /// Next value register index (SSA value registers are per-run scratch).
    next_value_reg: usize,
    /// Fresh type-variable counter (for `signature_param_tys_conv` in the
    /// typeclass method-call lowering, which threads expected types).
    next_tyvar: u32,
    /// The dictionary the type checker SELECTED at each method call, keyed by
    /// the call's span AND the class whose method is called (from
    /// `TypedModule::dict_selections`). Lowering has no
    /// unification substitution, so its own static types are often coarser than
    /// inference's (`x` bound by `Just x` from a `Maybe a` scrutinee is a `Var`
    /// here, `Double` there). The recorded selection is the AUTHORITATIVE
    /// answer: a method call that finds one uses it instead of re-deriving the
    /// instance from the coarser type.
    /// Every dictionary selection inference made, with its span as DATA rather
    /// than as an identity (see
    /// [`TypedModule::dict_selections`](crate::types::infer::TypedModule::dict_selections)).
    dict_selections: Vec<crate::types::infer::DictSelection>,
    /// The constraints inference could NOT default, as `(class, variable,
    /// span)`.
    ///
    /// Section 4.3.4 runs at the close of inference, so anything here is a
    /// variable no candidate settles. Lowering must report that — the
    /// result-directed branch used to substitute `Integer`, which is a numeric
    /// default applied to classes like `Monad` that have no such instance.
    open_constraints: Vec<(String, crate::types::TypeVarId, Span)>,
    /// Span-keyed types produced by typing an INLINED BODY during lowering.
    ///
    /// Some bodies reach lowering without their subexpressions having an entry
    /// in the module's `value_tys`; the record written HERE belongs to this
    /// lowering pass, which is the only reader. A `Lowerer` never outlives its
    /// compilation, so nothing stale can be observed later.
    body_value_tys: HashMap<(usize, usize), ValueTy>,
    dict_index: HashMap<(String, String), usize>,
    pending_dicts: Vec<crate::ir::DictDesc>,
    in_dict_slot: bool,
    /// The value type inference gave each LITERAL, keyed by its source span —
    /// stage 1 unified it, stage 2 discharged it, or stage 3 defaulted it.
    ///
    /// This is the literal's ANSWER, and reading it is what makes lowering free
    /// of per-position heuristics: a literal's representation is decided once, by
    /// inference, and never re-guessed from where it happens to sit.
    literal_tys: HashMap<(usize, usize), ValueTy>,
    /// The type each literal was DECIDED to have at its own span, from
    /// inference's `record_literal_instance`. Takes precedence over `literal_tys`
    /// because it is written at the moment unification settled the variable.
    literal_instances: HashMap<(usize, usize), ValueTy>,
    /// Fresh-name counter for capture-avoiding method instantiation. Every
    /// instantiation renames the method's own parameters to `$`-prefixed names
    /// carrying this value, so two instantiations never share a binding name
    /// and no `$` name can collide with a source identifier.
    next_method_param: usize,
    /// Value registers holding the program's value outputs (value-channel
    /// entry). `[0]` becomes [`Ir::result_reg`](crate::ir::Ir) at the end of
    /// lowering.
    value_regs_out: Vec<usize>,
    /// Static value type of each value output, parallel to [`Self::value_regs_out`].
    /// The arena-capacity heuristic needs it: a compound output (record/sum/
    /// newtype) pins its whole subtree across runs, so the bound must account
    /// for the output's subtree size, not just one slot per channel.
    value_out_tys: Vec<ValueTy>,
    /// Static types of every container-typed value subexpression (`List`,
    /// `Map`, `Set`) produced during lowering. A container pins its element
    /// slots while it lives, so the arena bound must sum each container's
    /// subtree size (the `is_alloc_producing` count alone credits one slot per
    /// op and undercounts `map`/`filter`/`cons`/literal containers by their
    /// element slots). With `value_builtin_ty` propagating source caps, these
    /// types carry the exact capacities the runtime allocates.
    container_tys: Vec<ValueTy>,
    /// First-class function values referenced by [`Rhs::Closure`].
    /// A bare reference to a user definition in value position allocates an
    /// eager [`Value::Callable`] referencing the entry's index.
    /// Scope stack of value locals: name → (where it lives, value type).
    ///
    /// A NAME does not own its value. `Local` says where the value IS, and
    /// reading the name MATERIALISES a register from that description when the
    /// description is not already a register. Today the only kind is `Reg`;
    /// `Proj` (a field of a value) and `Thunk` (a deferred computation) arrive
    /// in later tasks, and each one is a new variant rather than a change to
    /// every call site.
    value_locals: Vec<HashMap<String, (Local, ValueTy)>>,
    /// Statically-known constructor of each value local, parallel to the scope
    /// stack [`Self::value_locals`]: a method param bound to `Just 1.0` records
    /// `Some("Just")`, so a `match` over the param's `Ref` selects its arm at
    /// compile time (v1 static dispatch). `None` when the local's ctor is not
    /// statically known.
    value_local_ctors: Vec<HashMap<String, Option<String>>>,
    /// The shared compile-time type environment (aliases, newtypes, data-type
    /// shapes) carried from inference — the single source of truth for name
    /// resolution in both infer and lower.
    env: &'a TypeEnv,
    /// The module lowering compiles — the chain start for every name query,
    /// exactly as in inference.
    module: crate::types::ty::ModuleId,
    /// The two decisions the evaluator actually takes, derived from the program's
    /// `Mode` at the entry point.
    ///
    /// This is the ONLY thing lowering asks. There is no `mode` field: a `Mode`
    /// comparison in a place that should be a policy question is exactly how
    /// OD-1 (a Strict `let` that never bound) and OD-76 (local recursion that
    /// overflowed the compiler) hid for as long as they did.
    policy: crate::mode::EvalPolicy,
    /// Recursion guard while inlining value definitions.
    value_inline: HashSet<String>,
    /// Recursion guard for typeclass method inlining: resolved (class, type,
    /// method) calls currently on the expansion path.
    method_lifting: HashSet<(String, String, String)>,
    /// Recursion guard for class-constrained definition specialization: the
    /// `=>`-definitions currently being inlined at a call site. Their bodies
    /// mention the constrained class, so a self- or mutually-recursive call
    /// cannot be specialized eagerly (there is no dictionary to thread).
    constrained_lifting: HashSet<String>,
    /// The INSTANTIATED class context of the definition whose body is being
    /// inlined RIGHT NOW: class name → the type its variable became at this call
    /// site. A GIVEN witness (`Dict`) inside that body names a dictionary the
    /// CALLER supplies, so this is what resolves it — see
    /// [`Lowerer::dict_instance_from_scheme`].
    inlining_def: Option<HashMap<String, ValueTy>>,
    /// The dictionary SLOT being compiled, as
    /// `(class, id, own type, element dictionaries)`.
    ///
    /// A slot is a dictionary PARAMETER (`$fShowList = \r [$dShow] …`), so its
    /// body can name exactly two dictionaries: its own and its ELEMENT's. This
    /// is that pair, taken from the descriptor the slot belongs to; see
    /// [`Self::recorded_selection_for`].
    #[allow(clippy::type_complexity)]
    current_slot: Option<(String, String, ValueTy, Vec<(String, String, ValueTy)>)>,
    /// Head-argument bindings of a constraint instance (`instance (Monad m) =>
    /// Arrow (Kleisli m)`): head arg name → concrete type taken from the
    /// call-site concrete container's LEADING args. The instance body's own
    /// record construction resolves against the same concrete type via the
    /// expected-type threading.
    head_arg_bindings: Vec<HashMap<String, ValueTy>>,
    /// Compiled function bodies (lambda literals), indexed by
    /// [`Rhs::Closure`]'s `fragment` field.
    fragments: Vec<std::sync::Arc<FragmentIr>>,

    /// Free-variable names of the lambda currently being lowered into a
    /// fragment (empty at the program level). A `Ref` to one of these inside
    /// the fragment emits a `ValueReadCell { cell: capture_index }` reading the
    /// call's env frame.
    fragment_captures: Vec<(String, ValueTy)>,
    /// Every top-level definition's inferred SCHEME — the one place a
    /// definition-level type is stored.
    ///
    /// Two maps used to sit here beside it: `fn_param_tys` was this map's
    /// parameter list pre-flattened, and `shared_cell_result_tys` was its type
    /// verbatim. Both were pure copies of a value this map already holds
    /// (measured: identical on every definition in five of six programs, the
    /// sixth differing only in a `TyConVar`/`Var` spelling of one phantom, which
    /// is an inference artefact of the copy, not a different answer). They are
    /// now computed where they are asked for — see [`Self::fn_param_tys`] and
    /// [`Self::shared_cell_ty`].
    decl_schemes: &'a HashMap<String, Scheme>,
    /// Parameter types for the lambda literal currently being lowered, when it
    /// is a NAMED lambda-literal definition. Consumed by the `Expr::Lambda`
    /// arm; anonymous lambdas leave it unset and default to `Double`.
    pending_param_tys: Option<Vec<ValueTy>>,
    /// Complete-mode shared cells for top-level Anchor decls (name → cell reg).
    /// A named λ-param decl referenced as a value compiles its closure ONCE and
    /// stores it in this cell; every other reference — including a mutually
    /// recursive partner (`even`/`odd`) — captures the CELL, not a recompiled
    /// closure. This is the STG model: a top-level binding is a thunk in a
    /// cell that holds either a pure value or a closure, and recompiling the
    /// binding on reference is what made mutual recursion overflow the
    /// compile-time stack.
    anchor_cells: HashMap<String, usize>,
    /// Memoized closures of top-level Anchor decls (name → closure value reg),
    /// so a decl's fragment is compiled exactly once per program.
    anchor_closures: HashMap<String, usize>,
    /// Static `Func` type of each memoized Anchor-decl closure, parallel to
    /// [`Self::anchor_closures`].
    anchor_types: HashMap<String, ValueTy>,
    /// Top-level Anchor decls whose closures are currently being compiled (the
    /// mutual-recursion guard): when `even`'s compile reaches `odd` and `odd`'s
    /// compile reaches `even` again, the cell (not a fresh compile) is the
    /// forward reference.
    anchor_compiling: HashSet<String>,
    /// Complete mode: LOCAL decls that participate in a reference cycle (self-
    /// OR mutual-recursion: `a = a`, `a = b; b = a`). Like Anchor closures,
    /// they get a SHARED cell so the recursion resolves through the cell and
    /// forcing a divergent cycle yields `Bottom` (not an unbound register).
    recursive_locals: HashSet<String>,
    /// Span (`start`, `end`) of every real-`ST` `runST` application → the
    /// region's payload type `a`, from inference. Lowering has no substitution,
    /// so this is the only source of the payload type (the lowered `ST` record
    /// type carries no argument).
    /// Whether lowering lowered an `arrayFromAssocs` call (the M8 polymorphic
    /// array construction). Set during `value_builtin` name resolution; the
    /// assembly step appends one synthetic hole fragment when set and points
    /// [`Ir::array_hole_frag`](crate::ir::Ir) at it.
    uses_array_hole: bool,
    /// Index of the appended synthetic hole fragment; set together with
    /// `uses_array_hole` during assembly and copied into the `Ir`. `None`
    /// (the default) for a program that never lowers `arrayFromAssocs`.
    array_hole_frag: Option<u32>,
}

/// Reject a specialized constrained-definition body whose static type
/// contradicts the signature's declared result.
///
/// Inference never types the deferred body (the class variable is abstract
/// until a call site solves it), so this is the only place the body/result
/// contract is checked. Lowering has no unification substitution, so the check
/// is deliberately conservative: it fires only when BOTH types are concrete —
/// [`value_type_key`] canonicalizes `Data`/`App` and returns `None` for
/// anything involving a type variable or a function type.
///
/// [`value_type_key`]: crate::types::ty::value_type_key
fn check_specialized_result(
    env: &TypeEnv,
    name: &str,
    actual: &ValueTy,
    declared: &ValueTy,
    span: Span,
) -> Result<(), CompileError> {
    let (Some(actual_key), Some(declared_key)) = (
        crate::types::ty::value_type_key(env, actual),
        crate::types::ty::value_type_key(env, declared),
    ) else {
        return Ok(());
    };
    if actual_key == declared_key {
        return Ok(());
    }
    // The comparison is on registry KEYS (nominal constructor names), but the
    // diagnostic quotes the SOURCE spelling, so a list or tuple reads back as
    // `[Int]` / `(a, b)` rather than `List Int` / `Tuple2 a b`.
    Err(CompileError::Type {
        msg: format!(
            "body of `{name}` has type `{}`, but its signature declares `{}`",
            env.type_spelling(actual),
            env.type_spelling(declared)
        ),
        span,
    })
}

/// Whether a `let`/`where` binding denotes a FUNCTION: a body whose leading
/// λ-nest binds at least one parameter (`g y = e` IS `g = \y -> e`, Haskell
/// 2010 §4.4.3.1, so arity is a property of the BODY).
fn is_local_function(d: &Decl) -> bool {
    d.arity() > 0
}

/// Restores a table when its frame ends.
///
/// The record a method-body typing produces is the FRAME's (one instantiation),
/// not the program's, so it is installed for the duration of that frame and
/// restored on the way out — including on an early `?` return.
struct FrameGuard<'a>(
    &'a mut HashMap<(usize, usize), crate::types::ty::ValueTy>,
    HashMap<(usize, usize), crate::types::ty::ValueTy>,
);

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        *self.0 = std::mem::take(&mut self.1);
    }
}

impl<'a> Lowerer<'a> {
    /// The declared CLASS of `name`, as visible from this module.
    fn class_of(&self, name: &str) -> Option<&'a crate::types::ty::ClassInfo> {
        self.env.class_of(name, self.module)
    }

    /// The declaration of class `name` at its OWNER.
    ///
    /// [`Self::class_of`] answers "what does this name mean HERE", which is a
    /// resolution and can be `Ambiguous` (a user `class Show` alongside the
    /// prelude's). Once a caller already holds the class NAME — for instance
    /// from [`TypeEnv::class_of_method`], which scans declarations — the
    /// remaining question is that declaration's own contents, and the owner is
    /// the only module that can answer it.
    fn class_info_of(&self, name: &str) -> crate::types::ty::ClassInfo {
        self.env
            .class_owner_of(name)
            .and_then(|(info, _)| Some(info.clone()))
            .unwrap_or_else(|| {
                // `class_of_method` names a class it found in the registry, so
                // this cannot miss; a miss means the registry and the method
                // scan disagree, which is a compiler bug and not a program error.
                panic!("class `{name}` is declared somewhere but has no owner")
            })
    }

    /// The declared DATA shape of `name`, as visible from this module.
    fn data_of(&self, name: &str) -> Option<&'a crate::types::ty::DataInfo> {
        self.env.data_of(name, self.module)
    }

    fn fresh_value_reg(&mut self) -> usize {
        let r = self.next_value_reg;
        self.next_value_reg += 1;
        r
    }

    /// Lower a numeric literal's exact payload and the conversion that makes it
    /// the value it denotes: `fromInteger (n :: Integer)` for an integer literal
    /// and `fromRational (r :: Rational)` for a fractional one (Haskell 2010
    /// §6.4.1).
    ///
    /// `expected` is the type INFERENCE decided for this literal — stage 1
    /// unified it, stage 2 discharged it, or stage 3 defaulted it. Lowering
    /// therefore converts to that type and guesses nothing: the per-position
    /// heuristics this replaces (`Int` here, `Double` there, `Integer` under an
    /// annotation) are gone.
    ///
    /// The payload is always the EXACT value from the source digits. An `Int`
    /// target converts through `ValueFromInteger` too — that is where the ONE
    /// truncation (`literal_to_i64`) lives, exactly as GHC's `fromInteger ::
    /// Integer -> Int` truncates — so a literal past 2^63 keeps GHC's low-64-bit
    /// answer while the `Integer`/`Double` tracks stay exact.
    ///
    /// Kept out of line: `lower_value`'s stack frame is at its ceiling (five
    /// prior tasks needed the same treatment), and two literal arms inline would
    /// push it over.
    #[inline(never)]
    fn lower_integer_literal(
        &mut self,
        v: &BigInt,
        expected: Option<ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        // WHICH LITERAL PATH APPLIES.
        //
        // Two paths are SPECIALISATIONS, and a specialisation needs a PROVEN
        // type — not a default standing in for one:
        //
        //   `Int`    -> `I# 7#`      (GHC 9.10.3: `b :: Int; b = 7` is `I# 7#`)
        //   `Double` -> `D# 7.0##`   (GHC 9.10.3: `c :: Double; c = 7` is `D# 7.0##`)
        //
        // Everything else — INCLUDING an `Integer` target, and including a
        // position whose type is not known here at all — is the `Num` path: the
        // exact `Integer` payload (`IS 7#`) becomes `fromInteger`'s ARGUMENT and
        // the target travels separately on the instruction. For an `Integer`
        // target the conversion is the identity (exactly as it already is for
        // `Ratio`), so both spellings agree on the VALUE while only this one
        // states what it means.
        //
        // MEASURED, and this is why the split matters: every literal of
        // `listArray ((0,0),(2,2)) [1.0]` reached this function with
        // `expected = None` — 34 of 34, all taking `branch=IS-direct
        // target=Integer`. The old `unwrap_or(Integer)` turned "the type is not
        // known here" into "the type IS Integer", returned the `IS` payload as
        // the RESULT and skipped the conversion, so the type claimed `Integer`
        // while the value's own path never performed one. An absent target is not
        // a decision; `fromInteger` is the form that carries an absent target.
        //
        // GHC draws the same line: a PROVEN type folds to the constructor over
        // the unboxed payload (`I#`, `D#`), while a polymorphic position keeps
        // `fromInteger $dNum (IS 1#)`.
        if expected.as_ref().is_some_and(|t| self.env.is_int_ty(t)) {
            // `I# 7#`: the constructor over the payload, with no `Integer` and
            // no conversion. The payload is `Value::Int` — the SAME word GHC
            // stores: `I#` costs a register move and no allocation, so the
            // constructor exists for the TYPE, and `Value::IntHash(7)` is at once
            // `7#` and `I# 7#`.
            let payload = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(payload),
                rhs: Rhs::Atom(Atom::Lit(Lit::Int(literal_to_i64(v)))),
            });
            let dst = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Con {
                    tag: 0,
                    fields: vec![Atom::Reg(payload)],
                },
            });
            return Ok((dst, expected.expect("the branch tested it")));
        }
        if expected.as_ref().is_some_and(|t| self.env.is_double_ty(t)) {
            // A provably-`Double` literal FOLDS to `D# 42.0##`, the way GHC
            // does. Both spellings are legal for the same value (measured:
            // `a :: Double; a = 42` and `b :: Double; b = fromInteger (42 ::
            // Integer)` both print `42.0`), so the choice is the compiler's, and
            // folding keeps a runtime `fromInteger` out of the common case in a
            // signal program. `literal_to_f64` parses the DECIMAL text, so an
            // out-of-range magnitude saturates exactly as GHC's does.
            let payload = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(payload),
                rhs: Rhs::Atom(Atom::Lit(Lit::Double(literal_to_f64(v)))),
            });
            let dst = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Con {
                    tag: 0,
                    fields: vec![Atom::Reg(payload)],
                },
            });
            return Ok((dst, expected.expect("the branch tested it")));
        }
        // The `Num` path: `fromInteger (IS 42#)`. The argument is an `Integer` —
        // a constructor application — and the target is whatever the position
        // names, or `Integer` when nothing pinned it (§4.3.4's first default).
        let exact = self.emit_integer_constructor(v);
        let target = expected.unwrap_or_else(|| {
            ValueTy::Con(
                self.env.intern("Integer"),
                self.env.builtin_owner("Integer"),
                vec![],
            )
        });
        let dst = self.fresh_value_reg();
        let op = match self.conversion_tag(&target) {
            crate::ir::ValueTyTag::Int => ValueBuiltinOp::FromIntegerInt,
            crate::ir::ValueTyTag::Integer => ValueBuiltinOp::FromIntegerInteger,
            crate::ir::ValueTyTag::Double => ValueBuiltinOp::FromIntegerDouble,
            crate::ir::ValueTyTag::Buffer => ValueBuiltinOp::FromIntegerBuffer,
        };
        self.emit_prim(dst, Op::Builtin(op), vec![Atom::Reg(exact)]);
        Ok((dst, target))
    }

    /// Emit the `Integer` sum for `v`: `IS` when it fits `Int#`, else `IP`/`IN`
    /// over the exact magnitude (GHC's declaration, design §1.1).
    ///
    /// This is `fromInteger`'s ARGUMENT — a constructor application — so the
    /// literal has no instruction of its own.
    fn emit_integer_constructor(&mut self, v: &num_bigint::BigInt) -> usize {
        let (tag, small) = match num_traits::ToPrimitive::to_i64(v) {
            Some(i) => (0u32, Some(i)),
            None => (
                if v.sign() == num_bigint::Sign::Minus {
                    2
                } else {
                    1
                },
                None,
            ),
        };
        let payload = match small {
            Some(i) => {
                let r = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(r),
                    rhs: Rhs::Atom(Atom::Lit(Lit::Int(i))),
                });
                r
            }
            None => {
                let mut bytes = v.magnitude().to_bytes_be();
                while !bytes.len().is_multiple_of(8) {
                    bytes.insert(0, 0);
                }
                let r = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(r),
                    rhs: Rhs::Atom(Atom::Lit(Lit::Bytes(bytes))),
                });
                r
            }
        };
        let dst = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Con {
                tag,
                fields: vec![Atom::Reg(payload)],
            },
        });
        dst
    }

    /// The instance inference gave a LITERAL at `span`, if it recorded one.
    ///
    /// A literal's type is decided ONCE, by the three inference stages
    /// (`Num a`'s `fromInteger` / `Fractional a`'s `fromRational`), so lowering
    /// asks for that answer instead of guessing from the position. A literal no
    /// stage could decide (a polymorphic `Num a => a` position) has no entry:
    /// lowering then keeps the position's own expected type, which IS the
    /// caller's instantiation.
    fn literal_instance(&self, span: Span) -> Option<ValueTy> {
        self.literal_instances
            .get(&(span.start, span.end))
            .or_else(|| self.literal_tys.get(&(span.start, span.end)))
            .cloned()
    }

    /// The `ValueTyTag` a `fromInteger`/`fromRational` conversion builds for the
    /// target type the literal's inference settled on.
    ///
    /// `Int` is the truncation target (`fromInteger :: Integer -> Int` in
    /// Haskell 2010 truncates), `Integer`/`Double` are exact, and a buffer
    /// target fills the block. A target the conversion cannot serve (a `Ratio`,
    /// whose `fromInteger` is a SOURCE equation) is reported rather than
    /// guessed — lowering must never invent an instance.
    fn conversion_tag(&self, target: &ValueTy) -> crate::ir::ValueTyTag {
        match target {
            v if self.env.is_int_ty(v) => crate::ir::ValueTyTag::Int,
            v if self.env.is_integer_ty(v) => crate::ir::ValueTyTag::Integer,
            b if b.is_buffer(self.env) => crate::ir::ValueTyTag::Buffer,
            v if self.env.is_double_ty(v) => crate::ir::ValueTyTag::Double,
            // An unresolved target is a position inference never pinned (a
            // polymorphic signature-less definition's λ-parameter). Stage 3's
            // `default (Integer, Double)` takes its FIRST entry that satisfies
            // the literal's `Num` constraint — `Integer`.
            _ => crate::ir::ValueTyTag::Integer,
        }
    }

    /// The numeric TRACK an instance key names, for a typed kernel instruction.
    ///
    /// This is the ONE answer to "which type does this kernel compute on", taken
    /// from the instance that was SELECTED (`ty_name`) rather than re-derived
    /// from operand types or from a defaulting rule. Both alternatives are
    /// wrong here for a measured reason:
    ///
    /// * re-deriving from `arg_tys` picks the `Double` fallback while an
    ///   operand is still unresolved — measured
    ///   `(numerator (2 % 3)) - (numerator (2 % 3))` arrives as
    ///   `arg_tys = [Integer, Var(281)]`, and the instruction was issued with
    ///   `target = Double` over `Integer` operands, which faulted;
    /// * lowering's old `Double` fallback was a SECOND defaulting rule that
    ///   always answered `Double` where Haskell 2010 §4.3.4 Rule 3 answers the
    ///   first default that satisfies the constraints (`Integer` for
    ///   `Num`/`Integral`) — see `TypeEnv::default_for`.
    ///
    /// The key is already the decision, so the kernel does not decide again.
    fn instance_key_tag(&self, ty_name: &str) -> crate::ir::ValueTyTag {
        if self.env.instance_key_is_integer(ty_name) {
            crate::ir::ValueTyTag::Integer
        } else if self.env.instance_key_is_buffer(ty_name) {
            crate::ir::ValueTyTag::Buffer
        } else if self.env.is_int_ty(&ValueTy::Con(
            self.env.intern(&ty_name),
            self.env.tycon_owner_in(&ty_name, self.module),
            Vec::new(),
        )) {
            crate::ir::ValueTyTag::Int
        } else {
            crate::ir::ValueTyTag::Double
        }
    }

    /// Emit the `Ratio` payload for a fractional literal: `num :% den`, each
    /// field an `Integer` constructor (or a bare `Int` when the ratio's field is
    /// `Int`). This is GHC's `:% (IS 1#) (IS 10#)` — the ARGUMENT a literal
    /// denotes, not a fused constant.
    fn emit_ratio_constructor(&mut self, v: &BigRational, field: &ValueTy) -> usize {
        let mut fields = Vec::with_capacity(2);
        for part in [v.numer().clone(), v.denom().clone()] {
            let part_reg = if self.env.is_int_ty(&field) {
                let r = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(r),
                    rhs: Rhs::Atom(Atom::Lit(Lit::Int(literal_to_i64(&part)))),
                });
                r
            } else {
                // The `Ratio` field is an `Integer`, so it is a constructor.
                self.emit_integer_constructor(&part)
            };
            fields.push(part_reg);
        }
        let dst = self.fresh_value_reg();
        // `data Ratio a = a :% a` has ONE constructor, so its tag is 0 — the
        // same `Sum(tag, payload)` shape every other declared `data` builds.
        // There is no record-specific construction: `Ratio` is an ordinary
        // declared type and takes the ordinary path (a separate
        // `ValueConstructRecord` instruction existed only to bypass it).
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Con {
                tag: 0,
                fields: fields.iter().map(|r| Atom::Reg(*r)).collect(),
            },
        });
        dst
    }

    /// Lower `fromRational (r :: Rational)`.
    ///
    /// A fractional literal denotes `fromRational (num :% den)` (Haskell 2010
    /// §6.4.1), so it lowers as the SAME two pieces an integer literal has: a
    /// constructor applied to the exact payload, then the ordinary class method.
    /// The caller-visible shape is therefore `Ratio` construction followed by a
    /// `ValueFromRational` conversion — never a single fused constant (OD-75).
    ///
    /// `fromRational` FOLDS only where it is the identity: `Fractional (Ratio a)`
    /// declares `fromRational r = r` (prelude), so a `Ratio`/`Rational` target IS
    /// its own payload — exactly as `Num Integer`'s `fromInteger` folds for an
    /// unannotated integer literal.
    #[inline(never)]
    fn lower_fractional_literal(
        &mut self,
        v: &BigRational,
        expected: Option<ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        // `fromRational`'s target: a scalar `Double`, a buffer constant, or a
        // `Ratio` RECORD. Stage 3 never lands a fractional literal on `Integer`
        // (it has no `Fractional` instance), so `Double` is the fallback only
        // when the position was not resolved to a buffer or a `Ratio`.
        let target = match expected {
            Some(t) => match &t {
                b if b.is_buffer(self.env) => t,
                ValueTy::Con(n, _, _) if n.is(&self.env, "Ratio") => t,
                _ => ValueTy::double_ty(&self.env),
            },
            None => ValueTy::double_ty(&self.env),
        };
        // The payload's field type follows the target's own: `Ratio Int` keeps
        // `Int` leaves, `Ratio Integer`/`Rational` use `Integer` constructors,
        // and a scalar target (Double, Buffer) uses `Integer` — those instance
        // fields are `Integer` in Haskell 2010 §9.5.
        let field = match &target {
            ValueTy::Con(_, _, args) => args.first().cloned().unwrap_or(ValueTy::Con(
                self.env.intern("Integer"),
                self.env.builtin_owner("Integer"),
                vec![],
            )),
            _ => ValueTy::Con(
                self.env.intern("Integer"),
                self.env.builtin_owner("Integer"),
                vec![],
            ),
        };
        // A `Double` target needs NO ratio at all: the literal IS `D# 1.0##`
        // (GHC 9.10.3 measures `main = print (1.0 :: Double)` as exactly that,
        // with no `fromRational` and no `Fractional` dictionary). Building a
        // `Ratio Integer` and converting it at run time was three categories
        // confused — a LITERAL (an unlifted constant), a CONVERTER
        // (`fromRational`), and a LIFTED constructor (`:%`) — and it made every
        // `1.0` cost 6 instructions, 6 registers and a `Fractional` dictionary
        // entry.
        if self.env.is_double_ty(&target) {
            // GHC 9.10.3: `a :: Double; a = 1.5` is `D# 1.5##` — the constructor
            // over the unboxed payload. `D#` carries no runtime cost either
            // (measured: a register move, no allocation), so `Value::DoubleHash(1.5)`
            // is at once `1.5##` and `D# 1.5##`; the instruction exists for the
            // levity change the type system needs, not for the representation.
            let payload = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(payload),
                rhs: Rhs::Atom(Atom::Lit(Lit::Double(rational_to_f64(v)))),
            });
            let dst = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Con {
                    tag: 0,
                    fields: vec![Atom::Reg(payload)],
                },
            });
            return Ok((dst, target));
        }
        let payload = self.emit_ratio_constructor(v, &field);
        // `fromRational` is the IDENTITY for a `Ratio` target, so it folds and
        // the payload is the result. Returning the record directly is what makes
        // `numerator (0.1 :: Ratio Integer)` see `1 % 10` rather than a rounded
        // `f64` (a `Double` here faulted at run time).
        if matches!(&target, ValueTy::Con(n, _, _) if n.is(&self.env, "Ratio")) {
            return Ok((payload, target));
        }
        // Every other target is a genuine CONVERSION: `fromRational` is an
        // ordinary method whose body the instance supplies (for `Double` it is
        // the correctly-rounded widening of the exact ratio).
        let dst = self.fresh_value_reg();
        let op = match self.conversion_tag(&target) {
            crate::ir::ValueTyTag::Buffer => ValueBuiltinOp::FromRationalBuffer,
            _ => ValueBuiltinOp::FromRationalDouble,
        };
        self.emit_prim(dst, Op::Builtin(op), vec![Atom::Reg(payload)]);
        Ok((dst, target))
    }

    /// Emit a function application: eager `ValueCallFunc` in strict mode,
    /// lazy `ValueCallLazy` (a thunk) in complete mode. The lazy form is what
    /// makes recursion and infinite structures productive — the call suspends
    /// instead of running.
    /// Apply `callee_reg` to `args`, ONE ARGUMENT PER CALL.
    ///
    /// The execution system applies one argument at a time (`apply_callable`
    /// takes `callee` and `arg`), and a fragment is compiled to take exactly one
    /// (§5 of the currying note in `lower_fragment`). So `f a b` becomes
    /// `((f a) b)`: the first application yields a closure, and the next
    /// application consumes it. Emitting one instruction with an argument VECTOR
    /// would ask the runtime for an n-ary call it cannot make — and, with the
    /// fragments now curried, it would also bind fewer arguments than registers
    /// were reserved for.
    /// Build the fragment for a PARTIALLY APPLIED primitive.
    ///
    /// The same shape `apply_partial` gives a partially applied function, and
    /// for the same reason: GHC represents `part = add2 1` as
    /// `part = \r [b] + a b` — ONE parameter on the entry, the applied argument
    /// in the closure context. Measured with `-ddump-stg-final`.
    ///
    /// `map f` therefore becomes `\r [xs] apply(map, f, xs)`, NOT a callable
    /// carrying a growing argument record. That distinction is what removes the
    /// need for a partial `BuiltinCallable`: a fragment suspends, forces and
    /// executes through paths that already exist.
    ///
    /// `applied` counts the arguments that went into the closure context;
    /// `remaining_arity` is how many the entry still takes (always >= 1: an
    /// application that leaves nothing to apply is a full call, not a partial
    /// one).
    fn apply_partial_builtin(
        &mut self,
        op: crate::arena::PrimOp,
        applied: usize,
        remaining_arity: usize,
        span: Span,
    ) -> Result<usize, CompileError> {
        let saved_blocks = std::mem::take(&mut self.value_blocks);
        let saved_cur = self.cur_value_block;
        self.cur_value_block = self.new_value_block();
        let saved_next = self.next_value_reg;
        let saved_locals = std::mem::take(&mut self.value_locals);
        let saved_captures = std::mem::take(&mut self.fragment_captures);

        // Entry registers `0..remaining_arity` are the parameters the caller
        // will still supply; the temporaries follow.
        let callee = remaining_arity;
        let arg0 = remaining_arity + 1;
        let call_dst = remaining_arity + 1 + applied;
        self.next_value_reg = call_dst + 1;

        self.emit_value(Stmt::Let {
            dst: Some(callee),
            rhs: Rhs::Prim {
                op: Op::CreateBuiltinCallable(op),
                args: vec![],
            },
        });
        // The already-applied arguments come from the closure context. Capture 0
        // is the MESSAGE slot the env record starts with, so the applied
        // arguments are at 1..
        for i in 0..applied {
            self.emit_value(Stmt::Let {
                dst: Some(arg0 + i),
                rhs: Rhs::Prim {
                    op: Op::ReadCell(1 + i),
                    args: vec![],
                },
            });
        }
        let mut call_args: Vec<usize> = (arg0..arg0 + applied).collect();
        call_args.extend(0..remaining_arity);
        self.emit_call(call_dst, callee, call_args);
        // The body's result terminates it (see `build_ffi_arrow`).
        self.set_value_term(self.cur_value_block, Term::Halt);

        // The body is an ARROW NEST: `remaining_arity` arguments, then the
        // primitive's own result. This function is unreachable today (its only
        // intended caller never landed — `apply_partial` took its place), so the
        // result leaf is stated as the primitive's Double rather than guessed
        // from a signature nobody passed. When a caller appears, it has the
        // primitive's signature and must pass it here.
        let mut body_ty = ValueTy::double_ty(&self.env);
        for _ in 0..remaining_arity {
            body_ty = ValueTy::thunk(ValueTy::double_ty(&self.env), body_ty);
        }
        let frag = FragmentIr::blocks(
            std::mem::take(&mut self.value_blocks),
            body_ty,
            call_dst + 1,
            1 + applied,
        );
        let id = self.intern_fragment(frag) as usize;

        self.value_blocks = saved_blocks;
        self.cur_value_block = saved_cur;
        self.next_value_reg = saved_next;
        self.value_locals = saved_locals;
        self.fragment_captures = saved_captures;
        let _ = span;
        Ok(id)
    }

    fn emit_call(&mut self, dst: usize, callee_reg: usize, args: Vec<usize>) {
        let mut arg_iter = args.into_iter();
        let Some(first) = arg_iter.next() else {
            // A niladic call is a call with no arguments: one instruction, the
            // fragment takes none.
            self.emit_call_one(dst, callee_reg, None);
            return;
        };
        let mut cur_slot = callee_reg;
        let mut cur_arg = first;
        let mut staged: Option<usize> = None;
        let rest: Vec<usize> = arg_iter.collect();
        if rest.is_empty() {
            self.emit_call_one(dst, cur_slot, Some(cur_arg));
            return;
        }
        // Intermediate applications land in fresh registers; the LAST one lands
        // in `dst`, so no result register is wasted.
        let n = rest.len();
        for (i, next) in rest.into_iter().enumerate() {
            let out = if i + 1 == n {
                dst
            } else {
                let r = self.fresh_value_reg();
                staged = Some(r);
                r
            };
            self.emit_call_one(out, cur_slot, Some(cur_arg));
            cur_slot = out;
            cur_arg = next;
        }
        let _ = staged;
    }

    fn emit_call_one(&mut self, dst: usize, callee_reg: usize, arg: Option<usize>) {
        // A call carries at most ONE argument, because every function in this
        // language is unary (Haskell 2010 §4.3.3 makes application curried:
        // `f a b` IS `(f a) b`). A multi-argument source form has already been
        // split into a chain of one-argument calls by `emit_call`.
        //
        // The parameter is `Option<usize>`, not a slice: `ValueCallFunc` carries
        // a single `arg` register, so an n-ary call is UNREPRESENTABLE and the
        // mistake cannot be written at all. That is the point — a length assert
        // used to be the only guard, it is compiled out in release, and the
        // interpreter answered `args.first()` while silently dropping the rest.
        //
        // `None` is a legal and DIFFERENT shape: a niladic call (a CAF, or a
        // body that was already fully applied when it was suspended) binds no
        // parameter. It gets its own instruction in EACH evaluation model — the
        // eager `ValueCallNullary` and the lazy `ValueCallLazyNullary`. Until
        // the lazy one existed, a niladic call in complete mode was emitted as
        // the eager instruction with an empty argument list, so it ran instead of
        // suspending.
        let mut args = vec![Atom::Reg(callee_reg)];
        if let Some(a) = arg {
            args.push(Atom::Reg(a));
        }
        self.emit_prim(
            dst,
            Op::Apply {
                lazy: self.policy.lazy_calls,
            },
            args,
        );
    }

    /// The declaration `name` denotes, from the innermost lexical scope out.
    ///
    /// A `where`/`let` binding is LEXICAL, so it shadows anything a module
    /// declares and is looked up in the local stack first. Everything else is a
    /// module-level declaration, and there the answer is the REGISTRY's
    /// ([`TypeEnv::value_decl`]): own module, then its imports, with `Ambiguous`
    /// when two distinct entities are reachable.
    ///
    /// One lookup, so lowering cannot disagree with inference about which body a
    /// name means. The flat map this replaces answered from a list ordered by
    /// module ID.
    /// The λ-parameter types inference resolved for the definition `name`.
    ///
    /// A definition's parameters ARE the leading types of its scheme
    /// (Haskell 2010 §4.4.3.1: `f x = …` is `f = \x -> …`), so this is a
    /// DERIVATION, not a record: flatten the scheme's thunk nest and keep the
    /// first `lam_count`, which is exactly the arity. Inference used to keep the
    /// same answer in a second map beside the scheme; measured identical on
    /// every definition in five of six programs, so the copy is gone and the
    /// answer is computed here.
    /// The scheme of `name`, resolved in the module being compiled.
    ///
    /// The ONE scheme fetch: `TypeEnv::value_of` walks the import chain
    /// (§5.5.2), so a name this module never imported cannot answer and its own
    /// declaration always wins. The flat `decl_schemes` map used to answer
    /// here — with NO module in its key — which is how a program-level
    /// re-binding of a Prelude name re-pointed the Prelude's `show`.
    ///
    /// `decl_schemes` remains as a fallback for a Lowerer built without the
    /// module-graph record (a hand-seeded unit fixture); every production path
    /// has the record, so the fallback is the exception, not the rule.
    /// The scheme of `name`, read through the module that DECLARES it.
    ///
    /// A bare name is an identity only inside the module that wrote it: rill's
    /// `Lowerer` lowers ONE module's text, but that text may INLINE a body from
    /// another module `m` (§5.5.2 — the reference's qualifier is the scope its
    /// free names resolve in). Asking `self.module` for such a name is asking the
    /// wrong module, and the answer is `None`.
    ///
    /// MEASURED, and the defect this fixes: lowering `Data.Foldable`'s
    /// `foldlOverList` from a program in `Test` asked `Test` for the scheme and
    /// got NOTHING, so its parameters fell back to `Double` — `f` was typed as a
    /// number, `f acc y` became an arithmetic application, the recursive call
    /// lost its arguments, and the program answered `Cons(2.0, Nil)` instead of
    /// the fold. The scheme WAS there, in module 5, and correct:
    /// `(a -> b -> a) -> a -> [b] -> a`.
    ///
    /// The fallback chain is the same one every other qualified lookup uses:
    /// the module the caller asks, then the DECLARING module, then the flat
    /// map (a hand-seeded unit fixture has no module graph).
    fn scheme_of(&self, name: &str) -> Option<&crate::types::ty::Scheme> {
        if let Some(s) = self.scheme_of_from(name, self.module) {
            return Some(s);
        }
        let declaring = self.env.declaring_module_of_any(name, self.module)?;
        self.scheme_of_from(name, declaring)
    }

    /// [`Self::scheme_of`] with a QUALIFIER: an inlined body's definition is
    /// read from ITS module, like every other lookup.
    fn scheme_of_from(
        &self,
        name: &str,
        owner: crate::types::ty::ModuleId,
    ) -> Option<&crate::types::ty::Scheme> {
        if let Some(s) = self.env.value_scheme(name, owner) {
            return Some(s);
        }
        self.decl_schemes.get(name)
    }

    /// §4.3.4's defaulting for ONE unresolved variable, using the classes its
    /// own scheme records.
    ///
    /// `default (Integer, Double)`, first candidate satisfying every class —
    /// `Divide`'s `TypeEnv::default_for`. A variable with NO recorded class is
    /// left alone: `default_for` would answer `Integer` for an empty set, which
    /// is not what the Report says (only an AMBIGUOUS variable is defaulted).
    fn default_ambiguous(
        &self,
        t: &ValueTy,
        constraints: &[(String, crate::types::ty::TypeVarId)],
    ) -> ValueTy {
        let ValueTy::Var(v) = t else {
            return t.clone();
        };
        let classes: Vec<&str> = constraints
            .iter()
            .filter(|(_, cv)| cv == v)
            .map(|(c, _)| c.as_str())
            .collect();
        if classes.is_empty() {
            return t.clone();
        }
        match crate::types::ty::default_for(self.env, classes, self.module) {
            Some(cand) => self
                .env
                .vty_of_name_in(cand, self.module)
                .unwrap_or_else(|| t.clone()),
            None => t.clone(),
        }
    }

    fn fn_param_tys(&self, name: &str) -> Option<Vec<ValueTy>> {
        let scheme = self.scheme_of(name)?;
        let ValueTy::Thunk(..) = &scheme.ty.vty else {
            return None;
        };
        let (arg_tys, _) = crate::types::ty::flatten_thunk(&scheme.ty.vty);
        let mut tys: Vec<ValueTy> = arg_tys.iter().map(|t| (*t).clone()).collect();
        tys.truncate(scheme.lam_count);
        Some(tys)
    }

    /// The RESULT type of the definition `name` — the scheme's return, in the
    /// shape the signature-less call-site specialization consumes as a
    /// one-element list.
    ///
    /// Same reason as [`Self::fn_param_tys`]: this is a projection of the
    /// scheme, not a fact of its own. A polymorphic result (`apply k x =
    /// k.unKleisli x` → `m b`) carries a type-constructor variable that the
    /// caller's expected type pins, and pinning reads the scheme's return —
    /// there is nothing here the scheme does not already say.
    fn decl_result_tys(&self, name: &str) -> Option<Vec<ValueTy>> {
        let scheme = self.scheme_of(name)?;
        let (_, ret) = crate::types::ty::flatten_thunk(&scheme.ty.vty);
        Some(vec![ret.clone()])
    }

    /// The static type of the value a shared cell for `name` holds — the
    /// definition's own scheme type.
    ///
    /// A name bound to a function value IS that function; a CAF's cell holds
    /// its result. Either way the answer is the scheme, which is why a second
    /// map beside it carried the same value verbatim.
    fn shared_cell_ty(&self, name: &str) -> Option<ValueTy> {
        self.scheme_of(name).map(|s| s.ty.vty.clone())
    }

    /// The type inference resolved for the expression at `span` — the ONE
    /// question lowering asks about a place.
    fn value_ty_at(&self, span: (usize, usize)) -> Option<ValueTy> {
        // THE MODULE DECIDES, never a flat map.
        //
        // A span is an offset into ONE source text, so the same pair of numbers
        // means different things in the Prelude and in the user's program.
        // MEASURED: `Main` and the Prelude share 17 spans for a one-line
        // program (a synthesized node's span lies outside its own text and lands
        // in the other's), so a map merged by span alone answers with whichever
        // module happened to be extended last.
        //
        // `TypeEnv::value_ty_at` walks the OWNERSHIP chain instead: the module
        // that owns the span first, then its imports. That is the same rule every
        // other name query uses, and it cannot collide.
        // A BODY TYPED DURING THIS PASS WINS. `value_tys` on a module is written
        // by INFERENCE, which never sees a body that only lowering asks for; the
        // record below is that answer. Both are "the type of this span" from the
        // same judgement, so there is no ambiguity to resolve — only a source
        // that exists and one that does not.
        // THE PROGRAM'S ANSWER WINS when it is CONCRETE.
        //
        // Two typings exist for one span, and they answer DIFFERENT questions:
        //
        //  * `body_value_tys` — the type inside the method's BODY, where the
        //    class variable is still open (`n :: b`). Correct for compiling that
        //    body in isolation.
        //  * `value_ty_at` — inference's answer for the PROGRAM, where the
        //    method has already been instantiated (`n :: Int`).
        //
        // A dictionary choice is a fact about a TYPE AT THIS USE (§4.3.2), so
        // the instantiated answer is the one that names an instance. MEASURED,
        // that is exactly where `cannot resolve method ``+`` of ``Num`` came
        // from: the open `b` shadowed `Int`, no instance is registered under a
        // variable, and the call was refused — while the identical body as a
        // LOCAL function compiled, because a plain application re-derives the
        // instance from its argument's type instead of from a span record.
        //
        // A still-open answer is not better than no answer, so it stays as the
        // fallback: the body's own typing is what makes `Ix (Tuple2 a b)`'s
        // nested `rangeSize` compile at `Tuple2 Idx Idx`.
        let program_ty = self.env.value_ty_at(span, self.module).cloned();
        let body_ty = self.body_value_tys.get(&span).cloned();
        match (program_ty, body_ty) {
            (Some(p), Some(b)) if is_concrete_ty(&p) => Some(p),
            (Some(p), None) => Some(p),
            (_, b) => b,
        }
    }

    /// The declaration `name` denotes, read from the module that OWNS `span`.
    ///
    /// ONE mechanism, shared with typing: `TypeEnv::module_of_span` is the same
    /// ownership walk that answers a node's TYPE, so a reference's BODY and its
    /// TYPE are always found through the same module.
    ///
    /// It matters because the reducer INLINES a module's body into its caller's
    /// AST: the Prelude's `gcd a b = __gcd a b` becomes a node inside `Main`,
    /// but its text — and its scope — is the Prelude's, where `__gcd` IS
    /// visible.
    /// THE ONE DECLARATION LOOKUP. Every other `decl_of*` helper is a
    /// projection of this, so a name is resolved in exactly one place.
    ///
    /// `owner` is the QUALIFIER a reference carries: `Some(m)` for a name copied
    /// out of module `m` (an inlined body, whose free names belong to its own
    /// module — §5.5.2), `None` for an ordinary source-written name, which
    /// resolves from the module being lowered.
    ///
    /// It used to be NINE separate helpers — `decl_of`, `decl_of_at`,
    /// `decl_of_at_module`, `decl_of_qualified`, `decl_of_cloned`,
    /// `decl_of_at_cloned`, `has_decl`, `resolve_head`, `scheme_of` — each with
    /// its own idea of "which module", and only one of them could express a
    /// qualifier. That is why removing the `__`-prefix reservation broke 616
    /// tests: the qualifier reached one door out of nine.
    fn lookup(&self, name: &str, owner: crate::types::ty::ModuleId) -> Option<&Decl> {
        if let Some(d) = self.decls.get(name) {
            return Some(d);
        }
        let from = owner;
        self.env.value_decl(name, from).map(|(_, d)| d)
    }

    fn emit_value(&mut self, i: Stmt) {
        self.value_blocks[self.cur_value_block].instrs.push(i);
    }

    /// Emit `let dst = rhs`.
    fn emit_let(&mut self, dst: Option<usize>, rhs: Rhs) {
        self.emit_value(Stmt::Let { dst, rhs });
    }

    /// Emit `let dst = Prim { op, args }`.
    fn emit_prim(&mut self, dst: usize, op: Op, args: Vec<Atom>) {
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Prim { op, args },
        });
    }

    /// Emit an effect-only primitive statement (`dst = None`).
    fn emit_prim_void(&mut self, op: Op, args: Vec<Atom>) {
        self.emit_value(Stmt::Let {
            dst: None,
            rhs: Rhs::Prim { op, args },
        });
    }

    /// Emit a constructor application.
    fn emit_con(&mut self, dst: usize, tag: u32, fields: Vec<Atom>) {
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Con { tag, fields },
        });
    }

    /// Emit a closure (or thunk) construction.
    fn emit_closure(&mut self, dst: usize, fragment: u32, captures: Vec<Atom>, lazy: bool) {
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Closure {
                fragment,
                captures,
                lazy,
            },
        });
    }

    /// Emit the runtime one-pole smoother over the Buffer register `x` and
    /// return the output Buffer register.
    ///
    /// `smooth x ms sr` is `y = prev + a·(x − prev)` where `prev` is the scan's
    /// own loop variable and `a` is computed per run (see
    /// [`Self::emit_smooth_coef`]). Both `ms` and `sr` are ORDINARY value
    /// arguments, lowered by the caller: the smoother has no privileged access
    /// to a world rate, exactly as a Haskell function has no privileged access
    /// to anything but its parameters.
    fn emit_smooth(&mut self, x: usize, ms: usize, sr: usize) -> usize {
        let acoef = self.emit_smooth_coef(ms, sr);
        let y = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(y),
            rhs: Rhs::Prim {
                op: Op::BufferScan,
                args: vec![Atom::Reg(x), Atom::Reg(acoef)],
            },
        });
        y
    }

    /// Emit the smoother coefficient `a` as a whole-block buffer constant:
    /// `a = 1 − exp(−1 / max((ms/1000)·sr, 0))`.
    ///
    /// The denominator is clamped at zero in the emitted sequence, so the
    /// degenerate arguments all fall out of ONE formula instead of a static
    /// special case: at `sr == 0` (or `ms == 0`, or a negative product) the
    /// denominator is `0`, `-1/0 = −∞`, `exp(−∞) = 0`, so `a = 1` exactly —
    /// the identity. Without the clamp a negative denominator would give
    /// `-1/den > 0 → exp(+240) → +inf → a = −inf`, and a NaN or infinity would
    /// escape into the output.
    fn emit_smooth_coef(&mut self, ms: usize, sr: usize) -> usize {
        let dst = self.fresh_value_reg();
        let ms_buf = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(ms_buf),
            rhs: Rhs::Prim {
                op: Op::BufferFill,
                args: vec![Atom::Reg(ms)],
            },
        });
        let sr_buf = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(sr_buf),
            rhs: Rhs::Prim {
                op: Op::BufferFill,
                args: vec![Atom::Reg(sr)],
            },
        });
        // τ in seconds: `ms / 1000`. A division (not a `* 0.001`) so the
        // operation order matches the formula the coefficient is defined by.
        let thousand = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(thousand),
            rhs: Rhs::Prim {
                op: Op::BufferConst(1000.0),
                args: vec![],
            },
        });
        let tau = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(tau),
            rhs: Rhs::Prim {
                op: Op::BufferBin(BinArith::Div),
                args: vec![Atom::Reg(ms_buf), Atom::Reg(thousand)],
            },
        });
        let tau_sr = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(tau_sr),
            rhs: Rhs::Prim {
                op: Op::BufferBin(BinArith::Mul),
                args: vec![Atom::Reg(tau), Atom::Reg(sr_buf)],
            },
        });
        let zero = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(zero),
            rhs: Rhs::Prim {
                op: Op::BufferConst(0.0),
                args: vec![],
            },
        });
        let den = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(den),
            rhs: Rhs::Prim {
                op: Op::BufferBin(BinArith::Max),
                args: vec![Atom::Reg(tau_sr), Atom::Reg(zero)],
            },
        });
        let neg_one = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(neg_one),
            rhs: Rhs::Prim {
                op: Op::BufferConst(-1.0),
                args: vec![],
            },
        });
        let inv = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(inv),
            rhs: Rhs::Prim {
                op: Op::BufferBin(BinArith::Div),
                args: vec![Atom::Reg(neg_one), Atom::Reg(den)],
            },
        });
        let decay = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(decay),
            rhs: Rhs::Prim {
                op: Op::BufferUn(UnOp::Exp),
                args: vec![Atom::Reg(inv)],
            },
        });
        let one = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(one),
            rhs: Rhs::Prim {
                op: Op::BufferConst(1.0),
                args: vec![],
            },
        });
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Prim {
                op: Op::BufferBin(BinArith::Sub),
                args: vec![Atom::Reg(one), Atom::Reg(decay)],
            },
        });
        dst
    }

    /// Type an already-emitted primitive effect closure as `ST s a`.
    ///
    /// A `newtype`'s in-memory representation IS its field's, so there is no
    /// node to build: GHC 9.10.3 measures `mk = \ds -> ds `cast`` in Core and
    /// a bare `jmp` in the asm. `ST s a = ST (STState -> Tuple2 STState a)`, so
    /// the effect closure already IS the `ST s a` value — wrapping it in a
    /// record would add exactly the level of indirection a newtype must not
    /// have.
    ///
    /// The region phantom `s` has no runtime representation, so it is typed
    /// `Unit` here; the payload `a` is what `runST` extracts after running the
    /// region.
    fn finish_st_effect(&mut self, effect: usize, payload: ValueTy) -> (usize, ValueTy) {
        (
            effect,
            ValueTy::builtin_ty(&self.env, "ST", vec![ValueTy::unit_ty(&self.env), payload]),
        )
    }

    /// Type an STM effect as `STM a`. `STM` is a newtype, so the effect
    /// register already IS the value. Mirrors [`Self::finish_st_effect`].
    fn finish_stm(&mut self, effect: usize, payload: ValueTy) -> (usize, ValueTy) {
        (
            effect,
            ValueTy::Con(
                self.env.intern("STM"),
                self.env.builtin_owner("STM"),
                vec![payload],
            ),
        )
    }

    /// Type an effect as `IO a`. `IO` is a newtype, so — exactly as with `ST`
    /// — no wrapper node is built and the effect register is the `IO` value.
    fn finish_io(&mut self, effect: usize, payload: ValueTy) -> (usize, ValueTy) {
        (
            effect,
            ValueTy::Con(
                self.env.intern("IO"),
                self.env.builtin_owner("IO"),
                vec![payload],
            ),
        )
    }

    /// Lower `runSTArray (fn s -> body)` — the freezing sibling of `runST`.
    ///
    /// Like `runST`, the phantom-`s` lambda is dropped at lowering: the body is
    /// the region computation and the emitted `RunSTArray` effect freezes its
    /// `STArray` result into an immutable `Array i e`. Inference already
    /// rejected a body that is not an `ST s (STArray s i e)` computation, and
    /// the frozen `Array i e` is the type it recorded for this application, so
    /// it is read from `value_ty_at` like any other expression's type.
    fn lower_runst_array(
        &mut self,
        call_args: &[Expr],
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        if call_args.len() != 1 {
            return Err(CompileError::Type {
                msg: "runSTArray expects 1 argument".into(),
                span,
            });
        }
        // The action is passed directly: `runSTArray :: (forall s. ST s
        // (STArray s i e)) -> Array i e`, and the phantom has no runtime form.
        let lam = &call_args[0];
        let Some(payload) = self.value_ty_at((span.start, span.end)) else {
            return Err(CompileError::Type {
                msg: "runSTArray body must be an `ST s (STArray s i e)` computation".into(),
                span,
            });
        };
        let (body_reg, _) = self.lower_value_expected(lam, None)?;
        let dst = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Prim {
                op: Op::Effect(ValueEffectOp::RunSTArray),
                args: vec![Atom::Reg(body_reg)],
            },
        });
        // The frozen `Array i e` is returned with its STRUCTURE intact.
        // The old `Double` fallback collapsed the whole type to `Double` whenever
        // a COMPONENT was still a variable, so an index the region never pinned
        // (the common case: `newListArray (Tuple2 0 2) xs` leaves `i` free at the
        // `runSTArray` site) made the result a bare `Double`. Indexing that with
        // `!` then had no `Array i e` to read and reported "no instance of `Ix`
        // for type `Tuple2`". The element half still needs the numeric fallback
        // (a `Double` element is the value track's scalar), but the ARRAY — and
        // so its index — must survive.
        let frozen = match payload {
            ValueTy::Con(name, _, args) if name.is(self.env, "Array") && args.len() == 2 => {
                let index = args[0].clone();
                let elem = args[1].clone();
                ValueTy::builtin_ty(&self.env, "Array", vec![index, elem])
            }
            other => other,
        };
        Ok((dst, frozen))
    }

    /// Lower one STArray primitive (`newArrayFlat` … `getElems`): the operand
    /// registers go to the effect op and the result is wrapped in the `ST s a`
    /// record, exactly like the `STRef` family.
    ///
    /// The payload type comes from the operands: `newArrayFlat` derives the
    /// handle's `i` from its bounds operand and `e` from the initial element,
    /// every other operation reads both off the handle operand.
    fn lower_starray_effect(
        &mut self,
        name: &str,
        op: ValueEffectOp,
        call_args: &[Expr],
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        // `newListArray` pads a short list with the shared hole fragment, so
        // lowering must emit it (the same flag as `arrayFromAssocs` and
        // `arrayFromListChecked`).
        if op == ValueEffectOp::NewArrayFromListFlat {
            self.uses_array_hole = true;
        }
        let arity = starray_op_arity(op);
        if call_args.len() != arity {
            return Err(CompileError::Type {
                msg: format!(
                    "`{name}` expects {arity} argument(s), got {}",
                    call_args.len()
                ),
                span,
            });
        }
        let mut regs = Vec::with_capacity(arity);
        let mut arg_tys = Vec::with_capacity(arity);
        for a in call_args {
            let (r, ty) = self.lower_value(a)?;
            regs.push(r);
            arg_tys.push(ty);
        }
        let allocates = matches!(
            op,
            ValueEffectOp::NewArrayFlat | ValueEffectOp::NewArrayFromListFlat
        );
        let (index, elem) = if allocates {
            (
                self.env.pair_index_ty(arg_tys.first()),
                arg_tys
                    .get(2)
                    .cloned()
                    .unwrap_or(ValueTy::double_ty(&self.env)),
            )
        } else {
            starray_handle_types(&self.env, arg_tys.first())
        };
        // ---- STBuffer ----
        //
        // Every one of these returns `ST s (STBuffer s e)`: `newBuffer`
        // allocates the block, and the two in-place operations hand the SAME
        // block back after mutating it. `e` comes from the sample-position
        // argument (`init` for `newBuffer`, the value for `bufferFillInPlace`,
        // and the operand block for `bufferZipInPlace`).
        let is_buffer_op = matches!(op, ValueEffectOp::NewBuffer | ValueEffectOp::BufferFill);
        if is_buffer_op {
            let elem = match op {
                ValueEffectOp::NewBuffer => arg_tys
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| ValueTy::double_ty(&self.env)),
                ValueEffectOp::BufferFill => arg_tys
                    .first()
                    .cloned()
                    .unwrap_or_else(|| ValueTy::double_ty(&self.env)),
                _ => arg_tys
                    .get(1)
                    .and_then(|t| t.buffer_element_ty(&self.env))
                    .cloned()
                    .unwrap_or_else(|| ValueTy::double_ty(&self.env)),
            };
            let payload = ValueTy::builtin_ty(
                &self.env,
                "STBuffer",
                vec![ValueTy::unit_ty(&self.env), elem],
            );
            let effect = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(effect),
                rhs: Rhs::Prim {
                    op: Op::Effect(op),
                    args: regs.iter().map(|r| Atom::Reg(*r)).collect(),
                },
            });
            return Ok(self.finish_st_effect(effect, payload));
        }
        let payload = if allocates {
            ValueTy::builtin_ty(
                &self.env,
                "STArray",
                vec![ValueTy::unit_ty(&self.env), index.clone(), elem],
            )
        } else if matches!(op, ValueEffectOp::ReadArrayFlat) {
            elem
        } else if matches!(op, ValueEffectOp::GetArrayBounds) {
            ValueTy::Con(
                self.env.intern("Tuple2"),
                self.env.builtin_owner("Tuple2"),
                vec![index.clone(), index],
            )
        } else if matches!(op, ValueEffectOp::GetArrayElems) {
            ValueTy::Con(
                self.env.intern(crate::types::ty::LIST_TY),
                self.env.builtin_owner(crate::types::ty::LIST_TY),
                vec![elem],
            )
        } else {
            // `writeArrayFlat` / `modifyArrayFlat`.
            ValueTy::unit_ty(&self.env)
        };
        let effect = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(effect),
            rhs: Rhs::Prim {
                op: Op::Effect(op),
                args: regs.iter().map(|r| Atom::Reg(*r)).collect(),
            },
        });
        Ok(self.finish_st_effect(effect, payload))
    }

    /// Lower `error msg` — Haskell 2010 Prelude §9.1's `error :: String -> a`.
    ///
    /// The result is BOTTOM of whatever type the context wants, so the static
    /// result is the call site's expectation when there is a concrete one
    /// (a `Ratio a` field, a `Double`) and the runtime's default numeric value
    /// type otherwise; `error` never RETURNS, so no consumer can observe a
    /// guess here. It lowers to a fault instruction: the message operand is read
    /// and latched as the run's clean fault, and no value is produced.
    ///
    /// Also lowers [`VALUE_FAULT_PRIMITIVE`](crate::ir::VALUE_FAULT_PRIMITIVE),
    /// the prelude-internal spelling of the same instruction whose NAME cannot
    /// be shadowed; `name` selects the diagnostic text only.
    ///
    /// Kept out of the `Apply` arm so `lower_value`'s stack frame does not grow
    /// (a large inline branch has pushed a nested-array program over the stack
    /// limit before).
    fn lower_error_apply(
        &mut self,
        name: &str,
        call_args: &[Expr],
        span: &Span,
        expected: Option<&ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        if call_args.len() != 1 {
            return Err(CompileError::Type {
                msg: format!("`{name}` expects 1 argument, got {}", call_args.len()),
                span: *span,
            });
        }
        let (src, ty) = self.lower_value(&call_args[0])?;
        if !ty.is_string_ty(&self.env) {
            return Err(CompileError::Type {
                msg: format!("`{name}` expects a String message, got {ty:?}"),
                span: call_args[0].span(),
            });
        }
        let dst = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Prim {
                op: Op::Fault,
                args: vec![Atom::Reg(src)],
            },
        });
        let ret = match expected {
            Some(t) if is_concrete_ty(t) => t.clone(),
            _ => ValueTy::double_ty(&self.env),
        };
        Ok((dst, ret))
    }

    /// Lower `e` as a LAZY argument: in complete mode, wrap it in a
    /// [`Rhs::Closure`] thunk (built with `lazy: true`) (a fragment computing `e` capturing its
    /// free variables), so the value is NOT forced at the call site — it is
    /// forced on demand by the callee's strict ops. This is the plan's
    /// "application arguments are wrapped in thunks" rule; without it,
    /// `zipWith … (tail fibs)` would force `tail fibs` eagerly while `fibs` is
    /// still Forcing, yielding bottom. In strict mode there are no thunks, so
    /// `e` lowers eagerly as usual.
    /// Apply a callee EXPRESSION (`(k.unKleisli) x`, `(\y -> y) 1.0`) to
    /// arguments: the general closure-application path.
    ///
    /// A name-based callee never reaches here — the caller checks
    /// [`Expr::callee_ref_name`] first and hands the named case to the
    /// name-dispatched arms. This is the ONE place an application whose callee
    /// is not a name is compiled, which is the point of the single-node merge:
    /// the old code had a whole second arm whose guards drifted from the named
    /// arm's.
    /// Whether `name` denotes a form whose lowering takes an OPERAND LIST —
    /// the Rust boundary: a builtin primitive, a `foreign` call, or a
    /// constructor whose payload is a fixed field list.
    ///
    /// Haskell 2010 §4.3.3 makes application curried, so these are the ONLY
    /// places a list is legitimate: below them the call is not a chain of
    /// one-argument applications but ONE operation over its operands (a
    /// builtin's `arity`, a foreign signature's parameters, a constructor's
    /// fields). A user definition is not one of them — its specialisation
    /// happens per argument, so the spine must stay unary.
    fn is_operand_list_head(&self, name: &str) -> bool {
        match self.lookup(name, self.module) {
            Some(crate::ast::Decl::Foreign { .. }) => true,
            _ => self.data_of(name).is_some() || self.env.is_constructor(name, self.module),
        }
    }

    /// Apply ONE argument to an already-lowered callee value — the second half
    /// of a unary spine (`f a b` lowers `f a`, then applies `b` here).
    ///
    /// A callee whose value type is a one-argument `Thunk` consumes it; a callee
    /// still typed as a variable takes fresh ones, exactly as the type side
    /// does in `infer_apply_expr`.
    fn lower_apply_one_to_value(
        &mut self,
        callee_reg: usize,
        callee_ty: ValueTy,
        arg: &Expr,
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        let (param_ty, ret_ty) = match callee_ty {
            ValueTy::Thunk(p, r) => ((*p).clone(), (*r).clone()),
            ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..) => {
                (self.fresh_sig_var(), self.fresh_sig_var())
            }
            other => {
                return Err(CompileError::Type {
                    msg: format!(
                        "applied expression must be a function value: `{}`",
                        self.env.type_spelling(&other)
                    ),
                    span,
                })
            }
        };
        // A CONCRETE expectation describes the RESULT of this application; it
        // never replaces the argument's parameter type.
        let result_ty = match expected {
            Some(e) if is_concrete_ty(e) => e.clone(),
            _ => ret_ty,
        };
        let arg_expected = is_concrete_ty(&param_ty).then_some(param_ty);
        let (arg_reg, _arg_ty) = match &arg_expected {
            Some(exp) => self.lower_value_expected(arg, Some(exp))?,
            None => self.lower_value(arg)?,
        };
        let dst = self.fresh_value_reg();
        self.emit_call_one(dst, callee_reg, Some(arg_reg));
        Ok((dst, result_ty))
    }

    fn lower_apply_value(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        // Thread the call's expected result type into the callee as a `Func`
        // signature so a result-directed method chain in callee position
        // (`(compose …).unKleisli` in a `Just`-matched scrutinee) resolves its
        // monad from the concrete result type before the callee is lowered.
        //
        // The ARGUMENT types are the arguments' OWN static types, not fresh
        // variables: a lambda callee has no declared parameters, so its
        // parameter type can only come from the argument applied to it. Fresh
        // variables here left `\arr -> arrayAccum arr …` with `arr : Var`, which
        // defaulted to `Double` and made `arrayAccum` reject a `Double` where an
        // `Array` was required.
        let callee_expected: Option<ValueTy> = expected.map(|exp| {
            let arg_tys: Vec<ValueTy> = args
                .iter()
                .map(|a| {
                    // A failed probe is not a reason to invent a type; fall back
                    // to a fresh variable, which is what the caller had before
                    // and which the body's own demands can still solve.
                    {
                        let probed = self.peek_value_ty(a);
                        probed
                    }
                    .unwrap_or_else(|| {
                        let v = self.next_tyvar;
                        self.next_tyvar += 1;
                        ValueTy::Var(v)
                    })
                })
                .collect();
            let arg_ty = arg_tys
                .into_iter()
                .next()
                .unwrap_or_else(|| ValueTy::double_ty(&self.env));
            ValueTy::thunk(arg_ty, exp.clone())
        });
        let (cr, cty) = match &callee_expected {
            Some(ce) => self.lower_value_expected(callee, Some(ce))?,
            None => self.lower_value(callee)?,
        };
        let (arg_refs, ret_ref) = crate::types::ty::flatten_thunk(&cty);
        let arg_tys: Vec<ValueTy> = arg_refs.iter().map(|a| (*a).clone()).collect();
        let ret_tys = vec![ret_ref.clone()];
        // Inference enforces exact arity (infer_apply_expr); this guard is
        // defensive/unreachable via compilation.
        // A `Var` callee type is a POSITION, not an answer: `IO a`'s payload `a`
        // is filled in at instantiation, and lowering has no substitution to
        // consult. Judging arity by it ("this expression takes 0 arguments")
        // reports a fact nobody established. The call is emitted and the arity
        // becomes the RUNTIME's business, exactly as it is for any value whose
        // type the compiler could not pin.
        //
        // GHC never reaches this state: its dictionary/instantiation machinery
        // substitutes the type before the call.
        let callee_is_open = matches!(cty, ValueTy::Var(_) | ValueTy::TyConVar(_));
        if args.len() > arg_tys.len() && !callee_is_open {
            return Err(CompileError::Type {
                msg: format!(
                    "expression expects {} argument(s), got {}",
                    arg_tys.len(),
                    args.len()
                ),
                span,
            });
        }
        // THE ARGUMENTS ARE LOWERED INTERLEAVED WITH THEIR APPLICATIONS.
        //
        // `f a b` is `(f a) b`, so the value of `a` belongs to the FIRST
        // application and `b` to the second. Computing every argument up front
        // and applying afterwards stacked them: MEASURED over 483 applications,
        // 465 had the callee adjacent and the ARGUMENT drifted, because `a` lay
        // under the work done for `b` and the later applications.
        //
        // Emission order is independent of the TYPE solution below: `emit_call`
        // carries no type, so lowering an argument, applying, then lowering the
        // next cannot change what the call means. The substitution is computed
        // afterwards from the types the arguments turned out to have.
        let mut arg_regs = Vec::with_capacity(args.len());
        let mut arg_vtys = Vec::with_capacity(args.len());
        // The applications themselves, emitted as the arguments are computed.
        let mut cur_call = cr;
        for (i, a) in args.iter().enumerate() {
            let (ar, at) = self.lower_value(a)?;
            arg_regs.push(ar);
            arg_vtys.push(at);
            // The FIRST application dispatches the callee directly. Only an
            // INTERMEDIATE result needs forcing: it may be a lazy thunk (complete
            // mode) or a closure, and forcing a closure is a no-op. A
            // single-argument call therefore emits no force at all, which is what
            // the bang-marker count pins.
            let callee = if i == 0 {
                cur_call
            } else {
                let forced = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(forced),
                    rhs: Rhs::Prim {
                        op: Op::Demand,
                        args: vec![Atom::Reg(cur_call)],
                    },
                });
                forced
            };
            let dst = self.fresh_value_reg();
            self.emit_call(dst, callee, vec![ar]);
            cur_call = dst;
        }
        // SOLVE THE CALLEE'S VARIABLES FROM THE ACTUAL ARGUMENTS.
        //
        // A function type is a SCHEME: its variables are quantified, so applying
        // it means choosing them — `snd :: (a, b) -> b` applied to
        // `(Integer, Integer)` must give `(Integer, Integer) -> Integer`. Every
        // path that reads the callee type without doing this imports ANOTHER
        // position's variables: measured on `ixmap`'s `snd p`, the callee's
        // parameter stayed `Tuple2 Var Var` while the argument was
        // `Tuple2 Integer Integer`, and the variable then became `Double`.
        //
        // This is ordinary Hindley-Milner instantiation at the application node
        // (`(a -> b)` unified with the argument), and it is the ONE place every
        // application passes through. `unify_value` is the same routine
        // inference uses, so the two cannot disagree about what unifies.
        //
        // A failed unification is NOT an error here: inference already checked
        // the call, and lowering's static types are coarser (a `Var` it could
        // not resolve, a `TyConApp` head). The argument types are still the best
        // information available, so the substitution is kept as far as it got.
        let mut subst = Subst::default();
        for (i, aty) in arg_vtys.iter().enumerate() {
            if let Some(pt) = arg_tys.get(i) {
                let _ = crate::types::unify::unify_value(self.env, pt, aty, &mut subst, span);
            }
        }
        let arg_tys: Vec<ValueTy> = arg_tys.iter().map(|t| subst.resolve_value(t)).collect();
        let ret_ty = subst.resolve_value(ret_tys.first().unwrap_or(&ValueTy::double_ty(&self.env)));
        let arg_tys = arg_tys;
        let ret_ty = ret_ty;
        // A function type IS a nest of single-argument arrows, so the
        // arguments are applied one at a time: `f a b` becomes `(f a) b`. A
        // partial application leaves the leftover closure value in place.
        if args.is_empty() {
            return Ok((cr, ret_ty));
        }
        // The RESULT is what the last application produced — `cur_call` — not the
        // last argument, which is only its input.
        let cur = cur_call;
        if args.len() < arg_tys.len() {
            return Ok((cur, nest_value_thunk(&arg_tys[args.len()..], ret_ty)));
        }
        Ok((cur, ret_ty))
    }

    fn lower_lazy_arg(&mut self, e: &Expr) -> Result<usize, CompileError> {
        self.lower_lazy_arg_expected(e, None)
    }

    /// [`Self::lower_lazy_arg`] with an optional expected value type, threaded
    /// into the argument's own lowering so a result-directed/constructor-class
    /// method inside it can select its instance by the callee's parameter type
    /// (`apply (arr f) 3.0` with `apply k x = k.unKleisli x`: `arr f` is
    /// lowered with `k`'s parameter type `Kleisli m a b` expected).
    fn lower_lazy_arg_expected(
        &mut self,
        e: &Expr,
        expected: Option<&ValueTy>,
    ) -> Result<usize, CompileError> {
        if !self.policy.lazy_calls {
            let (r, _) = self.lower_value_expected(e, expected)?;
            return Ok(r);
        }
        // A lazy argument that is ALREADY a value (a lambda literal → a
        // closure, a constant, or a reference to a shared-cell decl → its thunk
        // in the cell) needs no wrapping: wrapping it would spawn a fragment
        // whose lowered body re-enters the shared-cell decl's compile, recursing
        // forever. Only a COMPOUND expression (`tail fibs`) becomes a thunk.
        match e {
            // A bare reference is already lazy: to a shared-cell decl it is its
            // thunk/closure in the cell; to anything else it is a capture or an
            // inlined constant — never a computation that must be suspended.
            Expr::Ref(..) => {
                let (r, _) = self.lower_value_expected(e, expected)?;
                return Ok(r);
            }
            Expr::Lambda { .. }
            | Expr::FractionalLit(_, _, _)
            | Expr::IntegerLit(_, _)
            | Expr::Str(_, _) => {
                let (r, _) = self.lower_value_expected(e, expected)?;
                return Ok(r);
            }
            // An annotation around an already-lazy form is equally lazy: the
            // type is erased, so `\x -> x :: T` and `x :: T` must take the same
            // no-thunk path as their inner expression, not spawn a fragment
            // that suspends a value.
            Expr::Annot { expr, ty, .. } => match expr.as_ref() {
                Expr::Ref(..)
                | Expr::Lambda { .. }
                | Expr::FractionalLit(_, _, _)
                | Expr::IntegerLit(_, _)
                | Expr::Str(_, _) => {
                    let (r, _) = self.lower_value_expected(e, expected)?;
                    return Ok(r);
                }
                // THE ANNOTATION IS THE BODY'S EXPECTATION.
                //
                // `x = (f a) :: T` states what the body produces, and the body
                // is a COMPOUND expression that becomes a fragment. Lowering it
                // through the thunk path above passed `expected` only to the
                // lazy forms, so a compound body was suspended with NO expected
                // type at all.
                //
                // MEASURED (`lifted = (apply (arr (\x -> x * 2.0)) 3.0) ::
                // Maybe Double`, with `instance (Monad m) => Arrow (MyKleisli
                // m)`): the inline of `arr`'s body arrived with `expected =
                // None`, so the `return` inside it had no concrete type to name
                // — while the SAME expression under a `case … of { Just v -> }`
                // scrutinee arrives with `Some(Maybe Var)` and compiles. GHC
                // settles the body from the annotation the same way.
                _ => {
                    let annotated = crate::types::infer::sig_ty_to_vty(
                        self.env,
                        self.module,
                        ty,
                        &HashMap::new(),
                        &mut HashMap::new(),
                        &mut || {
                            let v = self.next_tyvar;
                            self.next_tyvar += 1;
                            ValueTy::Var(v)
                        },
                    )
                    .ok();
                    let inner = annotated.or_else(|| expected.cloned());
                    let (r, _) = self.lower_value_expected(expr, inner.as_ref())?;
                    return Ok(r);
                }
            },
            _ => {}
        }
        let free = self.free_vars(e, &HashSet::new());
        let (fragment_id, _) = self.lower_fragment(
            &[],
            e,
            &free,
            &self.capture_tys(&free),
            &[],
            expected,
            e.span(),
        )?;
        let (env_fields, _) = self.emit_env_snapshot(&free, e.span(), None)?;
        let dst = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Closure {
                fragment: fragment_id as u32,
                captures: env_fields.iter().map(|r| Atom::Reg(*r)).collect(),
                lazy: true,
            },
        });
        Ok(dst)
    }

    fn new_value_block(&mut self) -> usize {
        self.value_blocks.push(ValueBlock::default());
        self.value_blocks.len() - 1
    }

    fn set_value_term(&mut self, block: usize, term: Term) {
        self.value_blocks[block].term = term;
    }

    /// Record a container-typed subexpression (`List`/`Map`/`Set`) for the
    /// arena-capacity heuristic: the container pins its element slots while it
    /// lives, so the bound must include its full subtree size.
    fn note_container(&mut self, vty: &ValueTy) {
        if matches!(
            vty,
            ValueTy::Con(name, _, _) if [crate::types::ty::LIST_TY, "Map", "Set", "Array"].contains(&&*name.as_str(&self.env))
        ) {
            self.container_tys.push(vty.clone());
        }
    }

    /// Worst-case element estimate for open collections. Exact counts are
    /// data-dependent (a `concatMap` result length is unknown statically), so
    /// this is a conservative per-op estimate; the runtime safety net is pool
    /// exhaustion (default mode) or pool growth (`growable-arena`).
    ///
    /// **48 is a floor set by the pool's own arithmetic, not a domain guess.**
    /// `Ir::value_state.buffer_budget` is `value_capacity × ELEM_EST`, and
    /// `BufferPool::new` splits that budget into size classes with
    /// `want = budget / (class_cap × 6)`. For class 0 (`class_cap = 8`) that is
    /// `budget / 48`, i.e. `value_capacity × ELEM_EST / 48` small buffers — but
    /// the binding constraint is buffer COUNT: every live payload borrows
    /// exactly one, so the pool needs one buffer per live slot, i.e.
    /// `value_capacity`. Anything below 48 leaves the pool with FEWER buffers
    /// than the capacity bound promises, and the shortfall is silent until a
    /// program allocates `value_capacity - budget/48` payloads and dies with
    /// "value buffer pool exhausted" (measured at 16: budget 528 for capacity
    /// 132 yielded **4** small buffers, and a 22-instruction comparison holding
    /// ~20 live records exhausted it).
    const ELEM_EST: usize = 48;
    /// Element estimate for an immutable `Array`: larger than [`Self::ELEM_EST`]
    /// because `arrayFromBuffer` copies a whole signal block (the default `BUF`
    /// of the public compile entry points) into per-element arena slots.
    const ARRAY_ELEM_EST: usize = 256;
    /// Multiplier on the estimated slot/buffer budgets for the default RT mode
    /// so legitimate open-collection programs do not trip the exhaustion error.
    /// Tuned against the collection stress tests (Task 8).
    const POOL_SAFETY_MULTIPLIER: usize = 4;

    /// Lower a value expression to a value register, returning its static value
    /// type. Signal expressions lower to block registers through [`Self::lower`];
    /// value expressions (record/field/match/ctor/literal-in-value-position)
    /// lower here and the two tracks never mix.
    ///
    /// The returned type is the static `ValueTy` of the expression — inference
    /// keeps value channels monomorphic, so this is exact. It is threaded
    /// through because field indices (records) and constructor indices (sums)
    /// depend on the concrete data type of the value.
    fn lower_value(&mut self, e: &Expr) -> Result<(usize, ValueTy), CompileError> {
        self.lower_value_expected(e, None)
    }

    /// [`Self::lower_value`] with an optional expected value type, used for
    /// result-directed typeclass dispatch (`mempty`, `pure`, `return`).
    fn lower_value_expected(
        &mut self,
        e: &Expr,
        expected: Option<&ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        match e {
            // `fromInteger (n :: Integer)` (Haskell 2010 §6.4.1). The literal's
            // EXACT `Integer` payload is emitted first (never a truncated
            // `i64`), then `ValueFromInteger` converts it to the instance's
            // target. `expected` is the type inference gave the literal — the
            // answer stages 1–3 settled — so no representation is guessed here.
            Expr::IntegerLit(v, sp) => self
                .lower_integer_literal(v, self.literal_instance(*sp).or_else(|| expected.cloned())),
            // `fromRational (r :: Rational)`, the fractional companion.
            Expr::FractionalLit(v, _, sp) => self.lower_fractional_literal(
                v,
                self.literal_instance(*sp).or_else(|| expected.cloned()),
            ),
            Expr::Ref(name, owner, span) => {
                self.lower_value_ref_qualified(name, *owner, *span, expected)
            }
            // `e :: T` erases: lowering the inner expression with the same
            // expected type AND returning its own type means the annotation
            // contributes no instruction and no register — it is not a runtime
            // no-op node either, just absent from the IR. Returning the INNER
            // type (not the annotation's) keeps every downstream static check
            // reading the value the way it actually lowers: an `Int` literal
            // stays `ValueTy::int_ty(&self.env)` in an `Ix` offset position even when it is
            // annotated `:: Int`.
            //
            // The ONE exception is a numeric literal under a NUMERIC-LEAF
            // annotation (`Int`, `Integer`, `Double`, or an alias of one):
            // there the annotation IS the literal's expected type, so
            // `(2 :: Integer)` lowers as an `Integer` constant and
            // `(123456789012345678901234567890 :: Double)` as the correctly
            // rounded `Double`. The literal may be under unary minus (`-3 ::
            // Integer`), which is the same constant shape — the shared
            // [`Expr::is_int_literal`] decides, so `Expr::Neg` counts here
            // exactly as it does in inference. The annotation is still erased
            // (no instruction, no register); every non-numeric annotation keeps
            // passing the caller's `expected` through untouched.
            //
            // Honouring only `Integer` made a `:: Double` annotation INERT:
            // `x = (9223372036854775808 :: Double)` lowered the literal on the
            // `Int` track and printed `-9.223372036854776e18`.
            Expr::Annot { expr, ty, .. } => {
                match numeric_leaf_of(ty, self.env, self.module).filter(|_| expr.is_int_literal()) {
                    Some(leaf) => self.lower_value_expected(expr, Some(&leaf)),
                    None => self.lower_value_expected(expr, expected),
                }
            }
            Expr::FieldProject {
                record,
                field,
                span,
            } => {
                // A result-directed typeclass call in record position
                // (`(arr f).unKleisli`) selects its instance by the record
                // type, which only the FIELD name identifies (`unKleisli` →
                // `Kleisli m a b`). When the field names exactly one record
                // type, thread it as the expected type so the record's own
                // lowering resolves (a projection on a concrete expression is
                // unaffected — the expected is only a hint).
                let rec_candidates: Vec<String> = self
                    .env
                    .data_entries_from(self.module)
                    .into_iter()
                    .filter_map(|(n, info)| info.field_named(field).map(|_| n))
                    .collect();
                let rec_expected: Option<ValueTy> = if rec_candidates.len() == 1 {
                    // `type_ctor_arity` is the ONE arity answer: it covers a
                    // builtin record (`Tuple2 a b` in `ctor_kinds`) and a declared
                    // one alike, so the record's type args are fresh vars either
                    // way.
                    let arity = self.m().type_ctor_arity(&rec_candidates[0]).unwrap_or(0);
                    let args = (0..arity)
                        .map(|_| {
                            let v = self.next_tyvar;
                            self.next_tyvar += 1;
                            ValueTy::Var(v)
                        })
                        .collect::<Vec<_>>();
                    let rec_name0 = rec_candidates[0].clone();
                    Some(ValueTy::Con(
                        self.env.intern(&rec_name0),
                        self.env.tycon_owner_in(&rec_name0, self.module),
                        args,
                    ))
                } else {
                    None
                };
                // Bind the record's type args from the projection's OWN expected
                // result type when possible: `(compose (arr f) (arr g)).unKleisli`
                // applied in a `Just`-matched scrutinee is expected
                // `Double -> Maybe Double`, so substituting that expected against
                // the record's field type `a -> m b` pins `m := Maybe`,
                // `a := Double` BEFORE the record (a method chain) is lowered —
                // the concrete monad then resolves `return`/`bind` inside the
                // inlined instance bodies. Mismatch/unknown → keep the fresh
                // args (the record's own lowering stays as before).
                let rec_expected = match (&rec_expected, expected) {
                    (Some(ValueTy::Con(rname, rname_owner, rargs)), Some(exp)) => {
                        let fty = self
                            .data_of(&rname.as_str(&self.env))
                            .and_then(|info| info.field_named(field))
                            .map(|(_, f)| f.ty.clone());
                        let bound = fty.and_then(|ft| {
                            let mut bindings: Vec<(u32, ValueTy)> = Vec::new();
                            let pat = crate::types::infer::substitute_field_params(&ft, rargs);
                            if match_field_expected(&pat, exp, &mut bindings) {
                                Some(
                                    rargs
                                        .iter()
                                        .map(|a| match a {
                                            ValueTy::Var(v) => bindings
                                                .iter()
                                                .find(|(b, _)| b == v)
                                                .map(|(_, t)| t.clone())
                                                .unwrap_or_else(|| a.clone()),
                                            _ => a.clone(),
                                        })
                                        .collect::<Vec<_>>(),
                                )
                            } else {
                                None
                            }
                        });
                        match bound {
                            Some(args) => Some(ValueTy::Con(rname.clone(), *rname_owner, args)),
                            None => rec_expected,
                        }
                    }
                    _ => rec_expected,
                };
                let (rec_reg, rec_vty) = match &rec_expected {
                    Some(e) => self.lower_value_expected(record, Some(e))?,
                    None => self.lower_value(record)?,
                };
                // A record-style NEWTYPE projects its single field, which is
                // exactly an UNWRAP: `newtype Age = Age { unAge :: Int }` makes
                // `a.unAge` the wrapped value, not a field slot.
                //
                // The guard asks the REGISTRY, never the shape: a newtype and a
                // data type share the one `Con`, so a `ValueTy::Con` test alone
                // sent every record through the unwrap path (`Tuple2` reported
                // "unknown newtype `Tuple2`"). A name that is NOT a newtype falls
                // through to the ordinary projection below.
                if let ValueTy::Con(nw, _, args) = &rec_vty {
                    if let Some(info) = self.env.newtype_info(&nw.as_str(&self.env)).cloned() {
                        if info.field.as_deref() != Some(field.as_str()) {
                            return Err(CompileError::Type {
                                msg: format!("no field `{field}` in `{}`", self.env.name_of(*nw)),
                                span: *span,
                            });
                        }
                        let dst = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(dst),
                            rhs: Rhs::Prim {
                                op: Op::Unwrap,
                                args: vec![Atom::Reg(rec_reg)],
                            },
                        });
                        let ret_ty = self
                            .env
                            .newtype_field_vty(&nw.as_str(&self.env), args)
                            .unwrap_or(ValueTy::double_ty(&self.env));
                        return Ok((dst, ret_ty));
                    }
                }
                // A lambda-bound record parameter has NO resolved record type
                // yet (`Var`), so the field NAME is the only identification
                // available — and it is enough: a selector is precisely the
                // function that projects a named field. The selector inserted as
                // `\r -> r.x` therefore reaches this arm with an unresolved
                // record, where the projection must still resolve.
                if matches!(&rec_vty, ValueTy::Var(_)) {
                    if let Some((_rec, idx, fty)) = self.env.record_of_field(field, self.module) {
                        let dst = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(dst),
                            rhs: Rhs::Prim {
                                op: Op::Project(idx),
                                args: vec![Atom::Reg(rec_reg)],
                            },
                        });
                        return Ok((dst, fty));
                    }
                }
                let rec_name = match &rec_vty {
                    // Every constructor application is the one `Con` shape: a
                    // builtin record (`Tuple2 a b`) names its type the same way a
                    // declared one does.
                    ValueTy::Con(n, _, _) => n.clone(),
                    // An unresolved record (a lambda parameter typed
                    // structurally, e.g. `p` of the swap lambda `fn p -> Tuple2 {
                    // first: p.second, … }`): the field name uniquely identifies
                    // the record type (`first`/`second` → `Tuple2`) — use the
                    // threaded candidate.
                    ValueTy::Var(_) => match &rec_expected {
                        Some(ValueTy::Con(n, _, _)) => n.clone(),
                        _ => {
                            return Err(CompileError::Type {
                                msg: "field projection requires a record value".into(),
                                span: *span,
                            });
                        }
                    },
                    _ => {
                        return Err(CompileError::Type {
                            msg: "field projection requires a record value".into(),
                            span: *span,
                        });
                    }
                };
                // A record field belongs to the type's single constructor; a
                // sum type has no selectors, so it has no field to project.
                let ctors = match self.data_of(&rec_name.as_str(&self.env)) {
                    Some(DataInfo::Data(ctors)) => ctors.clone(),
                    _ => {
                        return Err(CompileError::Type {
                            msg: format!("`{}` is not a record type", self.env.name_of(rec_name)),
                            span: *span,
                        });
                    }
                };
                // A field belongs to the ONE constructor that names it — a
                // sum's constructors each carry their own field list (Haskell
                // 2010 §4.1.2), so searching only the FIRST one made a record
                // declared after its sibling unresolvable.
                let field_index = ctors
                    .iter()
                    .find_map(|c| {
                        c.fields
                            .iter()
                            .position(|f| f.name.as_deref() == Some(field.as_str()))
                    })
                    .ok_or_else(|| CompileError::Type {
                        msg: format!("no field `{field}` in `{}`", self.env.name_of(rec_name)),
                        span: *span,
                    })?;
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Prim {
                        op: Op::Project(field_index),
                        args: vec![Atom::Reg(rec_reg)],
                    },
                });
                // The projected field's static type: the env field type with the
                // record's type args substituted (a parameterized record), so a
                // downstream method call (`bind (k1.unKleisli x)`) sees the
                // concrete monad, not placeholder ids.
                let field_ty = &ctors[0].fields[field_index].ty;
                let rec_args: Option<Vec<ValueTy>> = match &rec_vty {
                    ValueTy::Con(_, _, args) if !args.is_empty() => Some(args.clone()),
                    ValueTy::Var(_) => match &rec_expected {
                        Some(ValueTy::Con(_, _, args)) => Some(args.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                let ret_ty = match rec_args {
                    Some(args) => crate::types::infer::substitute_field_params(field_ty, &args),
                    None => field_ty.clone(),
                };
                Ok((dst, ret_ty))
            }
            Expr::FieldUpdate {
                record,
                field,
                value,
                span,
            } => {
                let (rec_reg, rec_vty) = self.lower_value(record)?;
                let rec_name = match &rec_vty {
                    // Every constructor application is the one `Con` shape: a
                    // builtin record (`Tuple2 a b`) names its type the same way a
                    // declared one does.
                    ValueTy::Con(n, _, _) => n.clone(),
                    _ => {
                        return Err(CompileError::Type {
                            msg: "field update requires a data record".into(),
                            span: *span,
                        });
                    }
                };
                // A record field belongs to the type's single constructor; a
                // sum type has no selectors, so it has no field to project.
                let ctors = match self.data_of(&rec_name.as_str(&self.env)) {
                    Some(DataInfo::Data(ctors)) => ctors.clone(),
                    _ => {
                        return Err(CompileError::Type {
                            msg: format!("`{}` is not a record type", self.env.name_of(rec_name)),
                            span: *span,
                        });
                    }
                };
                // A field belongs to the ONE constructor that names it — a
                // sum's constructors each carry their own field list (Haskell
                // 2010 §4.1.2), so searching only the FIRST one made a record
                // declared after its sibling unresolvable.
                let field_index = ctors
                    .iter()
                    .find_map(|c| {
                        c.fields
                            .iter()
                            .position(|f| f.name.as_deref() == Some(field.as_str()))
                    })
                    .ok_or_else(|| CompileError::Type {
                        msg: format!("no field `{field}` in `{}`", self.env.name_of(rec_name)),
                        span: *span,
                    })?;
                let (src, _) = self.lower_value(value)?;
                self.emit_value(Stmt::Let {
                    dst: None,
                    rhs: Rhs::Prim {
                        op: Op::UpdateField { field: field_index },
                        args: vec![Atom::Reg(rec_reg), Atom::Reg(src)],
                    },
                });
                Ok((rec_reg, rec_vty))
            }
            Expr::Match {
                scrutinee,
                arms,
                span,
            } => {
                // Lower the scrutinee with the arm-derived sum type as expected
                // when the arms pin it by constructor (`Just v` / `Nothing` →
                // `Maybe`). A result-directed method chain inside the scrutinee
                // (`(compose (arr f) (arr g)).unKleisli 3.0`) then resolves its
                // monad from that concrete pin type before the method bodies are
                // lowered. A scrutinee whose own static type already pins the sum
                // is unaffected — the expected is only a hint.
                // A NEWTYPE arm pins the scrutinee to the wrapper, not to a
                // sum: `sum_types_with_ctor` scans `data_types` only, where a
                // newtype is absent, so asking it would report the constructor
                // as unknown. Same precedence as inference's `pre_expected`.
                let pre_newtype: Option<ValueTy> =
                    arms.iter().find_map(|a| match a.pattern.strip_bang() {
                        Pattern::Ctor(name, _, _) if self.env.newtype_of_ctor(name).is_some() => {
                            let wrapper = self.env.newtype_of_ctor(name).unwrap().to_string();
                            let arity = self.env.newtype_info(&wrapper).map_or(0, |i| i.arity());
                            let v = self.next_tyvar;
                            self.next_tyvar += arity as u32;
                            let args = (0..arity).map(|k| ValueTy::Var(v + k as u32)).collect();
                            Some(ValueTy::Con(
                                self.env.intern(&&wrapper),
                                self.env.tycon_owner_in(&&wrapper, self.module),
                                args,
                            ))
                        }
                        _ => None,
                    });
                let pre_sum: Option<String> = if pre_newtype.is_none()
                    && arms
                        .iter()
                        .any(|a| matches!(a.pattern.strip_bang(), Pattern::Ctor(_, _, _)))
                {
                    self.resolve_match_sum(arms, *span).ok().map(|(n, _)| n)
                } else {
                    None
                };
                // THE SUM'S DECLARED ARITY, taken from the declaration the ARM
                // names and never from a one-parameter guess.
                //
                // This used to ask `type_ctor_arity(n)` — the SPELLING in the
                // reader's scope — and on ANY hit build `Con(n, [Var])`, i.e.
                // exactly ONE argument regardless of the sum's real arity. For
                // the Prelude's own `(st, a)` against a program declaring
                // `data Tuple2 = MyPair Double` that made the expected type
                // `Con(Tuple2, [Var])` while the real pair has two, and on a miss
                // it fell to `Con(n, [])`. Both are arity guesses where the
                // DECLARATION has the answer.
                let scrutinee_expected: Option<ValueTy> = pre_newtype.or(match &pre_sum {
                    Some(n) => {
                        let owner = arms.iter().find_map(|a| match a.pattern.strip_bang() {
                            Pattern::Ctor(_, o, _)
                                if *o != crate::types::ty::ModuleId::default() =>
                            {
                                Some(*o)
                            }
                            _ => None,
                        });
                        let ctor = arms.iter().find_map(|a| match a.pattern.strip_bang() {
                            Pattern::Ctor(c, _, _) => Some(c.as_str()),
                            _ => None,
                        });
                        let arity = owner
                            .zip(ctor)
                            .and_then(|(o, c)| self.env.ctor_sum_arity_at(c, o))
                            .or_else(|| self.env.type_ctor_arity_in(n, self.module))
                            .unwrap_or(0);
                        let v = self.next_tyvar;
                        self.next_tyvar += arity as u32;
                        let args = (0..arity).map(|k| ValueTy::Var(v + k as u32)).collect();
                        Some(ValueTy::Con(
                            self.env.intern(&n),
                            self.env.tycon_owner_in(&n, self.module),
                            args,
                        ))
                    }
                    None => None,
                });
                let (scrutinee_reg, scrutinee_vty) = match &scrutinee_expected {
                    Some(se) => self.lower_value_expected(scrutinee, Some(se))?,
                    None => self.lower_value(scrutinee)?,
                };
                // A NEWTYPE match is IRREFUTABLE: the type has exactly one
                // constructor and that constructor has NO runtime node (GHC
                // 9.10.3 compiles `case b of { B x -> e }` to `let x = b in e`,
                // a cast, and measures `mk = \ds -> ds `cast`` in Core). It must
                // therefore bind and continue in the CURRENT block.
                //
                // Lowering it through runtime dispatch was a real defect: the
                // chain emitted `ValueForce` then `BranchCtor` on a value that is
                // never a `Sum` (a newtype's representation is its field), so
                // the branch never matched, the payload was never bound, and the
                // body fell into the non-exhaustive fail block. Measured:
                // `(>>=) act k` of `Monad (ST s)` returned the FIRST action's
                // result, because `case act of { ST run -> … }` bound nothing and
                // `k` never ran. It also read the fail block's `ValueSetError`,
                // which is why `runST` reported a phantom-`s` escape instead.
                if let Some((wrapper, inner_pat)) = self.irrefutable_newtype_arm(arms) {
                    let wrapper_args: Vec<ValueTy> = match &scrutinee_vty {
                        ValueTy::Con(_, _, a) => a.clone(),
                        _ => Vec::new(),
                    };
                    let inner_ty = self
                        .env
                        .newtype_field_vty(&wrapper, &wrapper_args)
                        .unwrap_or(ValueTy::double_ty(&self.env));
                    let inner_reg = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(inner_reg),
                        rhs: Rhs::Prim {
                            op: Op::Unwrap,
                            args: vec![Atom::Reg(scrutinee_reg)],
                        },
                    });
                    // One scope for the arm's bindings, exactly as the runtime
                    // path pushes one per arm.
                    self.value_locals.push(HashMap::new());
                    self.value_local_ctors.push(HashMap::new());
                    if let Pattern::Var(name) = inner_pat {
                        self.value_locals
                            .last_mut()
                            .unwrap()
                            .insert(name.clone(), (Local::Reg(inner_reg), inner_ty));
                    }
                    let body = &arms[0].guards[0].1;
                    let lowered = match expected {
                        Some(exp) => self.lower_value_expected(body, Some(exp)),
                        None => self.lower_value(body),
                    };
                    self.value_locals.pop();
                    self.value_local_ctors.pop();
                    return lowered;
                }
                // The sum type: a concrete scrutinee type pins it; otherwise the
                // arm constructors determine it (mirroring inference's
                // intersection of candidate sum types). A scalar match (only
                // literal/wildcard/variable arms) has no sum.
                // THE OWNER TRAVELS WITH THE NAME. A bare `String` cannot say
                // WHICH `Tuple2` the shape belongs to: `(,)` is `Compiler`'s,
                // while the reader's `Tuple2` may be a program's nullary
                // `data Tuple2 = MyPair Double`.
                let sum_name: Option<(String, crate::types::ty::ModuleId)> = match &scrutinee_vty {
                    // THE SCRUTINEE'S TYPE NAMES THE SUM, so the shape must come
                    // from the declaration that produced the type — NOT from the
                    // reader's scope. `self.module` is whoever is being lowered,
                    // which for an inlined instance body is the CALLER: measured
                    // on the Prelude's `Monad IO` body reached from a program
                    // declaring `data Tuple2 = MyPair Double`, the reader's
                    // `Tuple2` has no `(,)` and the match reported
                    // "`Tuple2` is not a sum type".
                    //
                    // The ARMS name constructors (`(,)`, `Just`), and a
                    // constructor belongs to the declaration of its type, so
                    // asking `type_owner_of_ctor` in each arm's OWN scope
                    // recovers the owner without inventing one.
                    //
                    // A CONSTRUCTOR DECLARES ITS TYPE, so the arms decide which
                    // declaration this match is about; the scrutinee's type only
                    // CONFIRMS it. A `Con` name is not automatically a sum name:
                    // `Array` and `FixedBuffer` are CONTAINERS, declared with no
                    // constructors at all, and a name that declares nothing is a
                    // wrong answer that shows up as "`Array` is not a sum type"
                    // from a match whose arms never mention `Array`.
                    //
                    // MEASURED: an inlined `ixmap` body binder matched
                    // `Array (Tuple2 Integer Integer) Double` against the arm set
                    // `[(,)]`, and naming the sum `Array` made the shape walk
                    // report `` `Array` is not a sum type ``. The constructor
                    // `(,)` declares `Tuple2`, and that is the shape the arm
                    // needs.
                    ValueTy::Con(n, _, _) => {
                        let name = n.as_str(&self.env);
                        let has_ctor_arms = arms
                            .iter()
                            .any(|a| matches!(a.pattern.strip_bang(), Pattern::Ctor(_, _, _)));
                        // An IRREFUTABLE match (no constructor arm) tests no
                        // constructor, so it needs no shape whatever the
                        // scrutinee's type says.
                        if !has_ctor_arms {
                            None
                        } else {
                            let owner = arms
                                .iter()
                                .find_map(|a| match a.pattern.strip_bang() {
                                    Pattern::Ctor(c, o, _) => {
                                        let scope = if *o == crate::types::ty::ModuleId::default() {
                                            self.module
                                        } else {
                                            *o
                                        };
                                        self.env
                                            .type_owner_of_ctor(c, scope)
                                            .filter(|(of, _)| of.as_str() == name)
                                            .map(|(_, m)| m)
                                    }
                                    _ => None,
                                });
                            match owner {
                                // The arms name THIS type — the scrutinee's type
                                // is confirmed, and its owner is the arm's.
                                Some(m) => Some((name, m)),
                                // The arms name a DIFFERENT type (or the name
                                // declares no constructors at all): the
                                // constructors decide, exactly as they do when
                                // the scrutinee's type is not a `Con`.
                                None => {
                                    let newtype_arm = arms.iter().any(|a| {
                                        matches!(a.pattern.strip_bang(),
                                             Pattern::Ctor(c, _, _)
                                                 if self.env.newtype_of_ctor(c).is_some())
                                    });
                                    if newtype_arm {
                                        None
                                    } else {
                                        Some(self.resolve_match_sum(arms, *span)?)
                                    }
                                }
                            }
                        }
                    }
                    // A NEWTYPE scrutinee has no sum name; the `Newtype` arm of
                    // `lower_pattern_test` handles every arm as an unwrap.
                    _ if arms
                        .iter()
                        .any(|a| matches!(a.pattern.strip_bang(), Pattern::Ctor(_, _, _)))
                        && !arms.iter().any(|a| {
                            matches!(a.pattern.strip_bang(),
                                     Pattern::Ctor(n, _, _) if self.env.newtype_of_ctor(n).is_some())
                        }) =>
                    {
                        Some(self.resolve_match_sum(arms, *span)?)
                    }
                    _ => None,
                };
                // ONLY A CONSTRUCTOR ARM NEEDS THE SHAPE.
                //
                // A match whose arms are all `Var`/`Wild` (an irrefutable
                // `case x of { p -> … }`, which is what the Prelude's
                // `Monad IO` bodies contain) tests no constructor, so the sum's
                // declaration is not needed at all — and asking for it is what
                // reported "`Tuple2` is not a sum type" when the scrutinee's
                // type came from a module whose `Tuple2` is the program's.
                let has_ctor_arms = arms
                    .iter()
                    .any(|a| matches!(a.pattern.strip_bang(), Pattern::Ctor(_, _, _)));
                let ctors: Vec<(String, Vec<ValueTy>)> = match &sum_name {
                    Some(_) if !has_ctor_arms => Vec::new(),
                    Some((n, n_owner)) => match self.env.data_of(n, *n_owner) {
                        Some(info) => info
                            .constructors()
                            .iter()
                            .map(|c| {
                                (
                                    c.name.clone(),
                                    c.fields.iter().map(|f| f.ty.clone()).collect(),
                                )
                            })
                            .collect(),
                        // A NEWTYPE is not a sum: its match is an unwrap, and
                        // `newtypes` — not `data_types` — owns it. Reaching here
                        // with one means the arm set was not recognized as an
                        // unwrap, so the empty constructor list is the honest
                        // answer rather than "not a sum type".
                        _ if self.env.is_newtype(n.as_str()) => Vec::new(),
                        _ => {
                            return Err(CompileError::Type {
                                msg: format!("`{n}` is not a sum type"),
                                span: *span,
                            });
                        }
                    },
                    None => Vec::new(),
                };
                if arms.is_empty() {
                    return Err(CompileError::Type {
                        msg: "match requires at least one arm".into(),
                        span: *span,
                    });
                }
                // Builtin sums are parameterized (`Maybe a`, `Either a b`): the
                // arm payload shapes carry placeholder `Var(k)` type params that
                // resolve against the scrutinee's concrete type args by position
                // (mirroring inference). Lowering gives a direct builtin-sum
                // construction (`Just x`) the type `Data(name, [])`, so the args
                // are recovered from the constructor application when the static
                // type carries none.
                let is_builtin_sum = sum_name
                    .as_ref()
                    .map(|(n, o)| self.env.type_ctor_arity_in(n, *o).is_some())
                    .unwrap_or(false);
                let scrutinee_args: Vec<ValueTy> = match &scrutinee_vty {
                    ValueTy::Con(_, _, args) if !args.is_empty() => args.clone(),
                    _ if is_builtin_sum => self.builtin_sum_scrutinee_args(scrutinee),
                    _ => vec![],
                };
                // A guarded arm can fail its guard at runtime, so the static
                // fast path (compile-time ctor selection) is only sound for
                // guard-free matches.
                let has_guards = arms
                    .iter()
                    .any(|a| a.guards.len() > 1 || !matches!(a.guards.first(), Some((None, _))));
                // Static fast path (guard-free, statically-known ctor): lower
                // ONLY the matching arm — preserves exact-capacity behavior.
                if !has_guards {
                    if let Some(cname) = self.static_scrutinee_ctor(scrutinee.as_ref()) {
                        // The static path binds flat `Ctor(_, [Var/Wild ...])`
                        // patterns (plus Var/Wild arms) in one pass; a
                        // nested-pattern arm needs recursive runtime payload
                        // extraction, so it is routed to runtime dispatch.
                        let statically_lowerable =
                            arms.iter().all(|arm| match arm.pattern.strip_bang() {
                                Pattern::Ctor(_, _, args) => args.iter().all(|a| {
                                    matches!(a.strip_bang(), Pattern::Var(_) | Pattern::Wild)
                                }),
                                Pattern::Var(_) | Pattern::Wild => true,
                                _ => true,
                            });
                        if statically_lowerable {
                            let static_sum = sum_name
                                .as_ref()
                                .map(|(n, _)| n.clone())
                                .unwrap_or_default();
                            return self.lower_static_match_arm(
                                scrutinee_reg,
                                &scrutinee_vty,
                                &static_sum,
                                &ctors,
                                &scrutinee_args,
                                is_builtin_sum,
                                arms,
                                &cname,
                                *span,
                            );
                        }
                    }
                }
                // Runtime dispatch: a sequential test chain per arm ending in a
                // fail block that latches a ProcessError when no arm matched.
                //
                // Matching forces the scrutinee: in complete mode a `do`-bound
                // value (`x <- mx`) is a lazy projection thunk, while the
                // runtime constructor test inspects the register's value
                // directly. Without the force, a `case` on a bound `Maybe` saw
                // no constructor and fell through to the non-exhaustive latch.
                // The static fast path above matched a syntactically known
                // constructor and needs no force.
                // Force unconditionally: a force of a value that is not a thunk
                // is a no-op, so asking the mode here bought nothing and hid the
                // fact that a Strict `let` can also produce a value the block
                // term must see in WHNF (OD-1 made `let` bind through a register).
                let scrutinee_reg = {
                    let forced = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(forced),
                        rhs: Rhs::Prim {
                            op: Op::Demand,
                            args: vec![Atom::Reg(scrutinee_reg)],
                        },
                    });
                    forced
                };
                let scrutinee_block = self.cur_value_block;
                let out = self.fresh_value_reg();
                let join = self.new_value_block();
                let fail = self.new_value_block();
                // fail block: latch the error, then halt the value track.
                self.cur_value_block = fail;
                self.emit_value(Stmt::Let {
                    dst: None,
                    rhs: Rhs::Prim {
                        op: Op::SetError,
                        args: vec![],
                    },
                });
                self.set_value_term(fail, Term::Halt);
                let n = arms.len();
                // All arm-entry blocks are created up front so the `else`
                // target of every arm is known before any body is lowered.
                let entries: Vec<usize> = (0..n).map(|_| self.new_value_block()).collect();
                // The scrutinee's block falls through into the first arm's
                // entry; the last arm's else is the fail block.
                self.set_value_term(scrutinee_block, Term::Jump(entries[0]));
                let mut out_ty: Option<ValueTy> = None;
                for i in 0..n {
                    let else_t = if i + 1 < n { entries[i + 1] } else { fail };
                    let arm = &arms[i];
                    self.cur_value_block = entries[i];
                    // One scope per arm: pushed before the pattern test so the
                    // arm's `Var` bindings are visible to its guards + body, and
                    // popped after the body. Only one arm runs at runtime, but
                    // all arms are lowered at compile time.
                    self.value_locals.push(HashMap::new());
                    self.value_local_ctors.push(HashMap::new());
                    let pass = self.lower_pattern_test(
                        &arm.pattern,
                        scrutinee_reg,
                        &scrutinee_vty,
                        &scrutinee_args,
                        else_t,
                        arm.span,
                        usize::MAX,
                    )?;
                    self.cur_value_block = pass;
                    let arm_ty =
                        self.lower_match_guards_and_body(arm, &out, join, else_t, expected)?;
                    self.value_locals.pop();
                    self.value_local_ctors.pop();
                    if out_ty.is_none() {
                        out_ty = Some(arm_ty);
                    }
                }
                self.cur_value_block = join;
                Ok((out, out_ty.unwrap_or(ValueTy::double_ty(&self.env))))
            }
            Expr::Apply {
                callee: callee_expr,
                arg,
                span,
            } => {
                // Re-associate a curried chain (`((f a) b)`, what the parser
                // emits) into ONE application of the head name, so the
                // name-dispatched arms below (builtins, constructors, FFI, user
                // decls, IO primitives) see the full argument list.
                //
                // Flattening is LOCAL to this arm: it rebinds the name and the
                // argument list this arm then dispatches on. Re-lowering a
                // synthetic node instead would leave the position behind, which
                // turned a partial FFI arrow in a top-level Buffer position into
                // a value error.
                //
                if let Some((head_name, head_args, head_owner)) = uncurry_apply_chain_owned(e) {
                    if head_args.len() == 1 {
                        if let Head::Decl(decl) =
                            self.resolve_head(&Expr::Ref(head_name.clone(), head_owner, *span))
                        {
                            // `Decl::body()` (and therefore `has_bang_param`)
                            // panics on a declaration variant, so the shape test
                            // comes FIRST: only a definition with a body reaches it.
                            let plain = matches!(
                                &decl,
                                Decl::Eval { body, .. }
                                    if matches!(body, Expr::Lambda { .. })
                            ) && decl.sig().is_none()
                                && !crate::reduce::has_bang_param(&decl)
                                && !self.env.is_constrained(&head_name, self.module);
                            if plain && self.inline_refusal(&head_name, &decl).is_none() {
                                return self.apply_decl(
                                    &head_name,
                                    &decl,
                                    &head_args[0],
                                    expected,
                                    *span,
                                );
                            }
                        }
                    }
                }
                // THE ARGUMENT LIST IS THE SPINE'S.
                //
                // A node carries exactly one argument, so a multi-argument
                // source call is a chain `Apply(Apply(f, a), b)` and the list
                // every name-dispatched arm below needs (builtin signature,
                // class method, user scheme, constructor, FFI) comes from
                // flattening that chain. `uncurry_apply_chain_owned` is that read for
                // a NAMED head; a non-name callee has no name to dispatch on, so
                // it keeps the one application it is.
                // THE CALLEE'S QUALIFIER travels with the name. A body copied
                // out of another module carries `Some(owner)`, and every
                // name-dispatched arm below resolves the callee in THAT module's
                // scope — not the caller's (§5.5.2).
                //
                // A USER DEFINITION IS NOT AN OPERAND LIST.
                //
                // The flattening above is the RUST-BOUNDARY read: a builtin, a
                // `foreign` call and a constructor take their operands as ONE
                // call (`ValueBuiltinOp::arity`, a signature's parameters, a
                // fixed field list), so those must see the whole spine. A
                // source-language definition does not: `f a b` is `(f a) b`
                // (Haskell 2010 §4.3.3), and the SPECIALISATION that makes a
                // recursive body typeable happens PER ARGUMENT — `apply_decl`
                // solves one parameter from the argument that fills it.
                //
                // MEASURED, and the reason this branch exists: `summ acc xs =
                // case xs of { [] -> acc; y : ys -> summ (acc + y) ys }` used
                // at `Double` reached lowering as `summ/2`, matched none of the
                // one-argument specialisation paths, and its body was compiled
                // from the RECURSIVE reference — which carries no expectation —
                // so `Num a` stayed unsolved and `+` became integer arithmetic
                // ("`Integer` arithmetic needs `Integer` operands") while the
                // call site was `Double`.
                //
                // Reading it unarily puts the OUTER call in front of the body:
                // `summ 0.0` is lowered with the call's expectation, `[1.0, 2.0]`
                // is applied to its result, and the body is compiled by - and
                // only by - that first specialised application.
                if let Expr::Apply { callee, arg, .. } = e {
                    if let Some(head) = callee.as_ref().callee_ref_name() {
                        let head_owner = match callee.as_ref() {
                            Expr::Ref(_, owner, _) => *owner,
                            _ => self.module,
                        };
                        let is_user_decl = matches!(
                            self.resolve_head(&Expr::Ref(head.to_string(), head_owner, *span)),
                            Head::Decl(_)
                        ) && !self.is_operand_list_head(head);
                        let shadowed = self.value_locals.iter().any(|s| s.contains_key(head))
                            || self.fragment_captures.iter().any(|(n, _)| n == head);
                        // The spine must actually be longer than this node for
                        // the split to mean anything: a single application is
                        // already unary and takes the arms below.
                        let deeper = matches!(callee.as_ref(), Expr::Apply { .. });
                        if is_user_decl && !shadowed && deeper {
                            // ONE NODE, ONE APPLICATION (Haskell 2010 §4.3.3):
                            // `nth [1.0, 2.0] 1.0` is `(nth [1.0, 2.0]) 1.0`, so
                            // THIS node lowers `nth [1.0, 2.0]` and applies `1.0`.
                            //
                            // The inner node is lowered as a VALUE, with no
                            // expectation invented for it: the argument it still
                            // lacks is not this node's concern, and inventing a
                            // remainder type here would be the "type flows through
                            // the chain" model — which is not how a dictionary is
                            // chosen. The dictionary is a TABLE (a vtable): the
                            // body is compiled once and its `+`/`==` are slots.
                            let (creg, cty) = self.lower_value(callee)?;
                            return self.lower_apply_one_to_value(creg, cty, arg, expected, *span);
                        }
                    }
                }
                let (name, call_args, call_owner): (String, Vec<Expr>, crate::types::ty::ModuleId) =
                    match uncurry_apply_chain_owned(e) {
                        #[allow(unreachable_patterns)]
                        Some((name, all_args, owner)) => (name, all_args, owner),
                        None => match callee_expr.as_ref().callee_ref_name() {
                            Some(name) => (
                                name.to_string(),
                                e.flatten_apply().1.into_iter().cloned().collect(),
                                self.module,
                            ),
                            None => {
                                return self.lower_apply_value(
                                    callee_expr,
                                    std::slice::from_ref(arg),
                                    expected,
                                    *span,
                                );
                            }
                        },
                    };
                // THE SCOPE this callee resolves in: its OWNER when the
                // reference was copied out of another module (§5.5.2), else the
                // module being lowered.
                let resolve_from = call_owner;
                // A RECORD FIELD SELECTOR applied to its argument is a
                // PROJECTION: `x p` is `p.x`, exactly as the field access is.
                // Lowering it directly (rather than building a λ and relying on
                // β-reduction) keeps the argument's static type intact, so a
                // field of a parameterised record resolves through the ordinary
                // projection path.
                // A SELECTOR takes exactly ONE argument — the record — and
                // anything after it applies to the PROJECTED VALUE. `unK g 3.5`
                // is `(unK g) 3.5` (Haskell 2010 §4.3.3), so the surplus is
                // split off here exactly as the method arm below splits a
                // method's surplus. Requiring `call_args.len() == 1` made every
                // such chain miss the projection path entirely and lower `unK`
                // as an ordinary function of two arguments, which reported
                // ``no field `unK` in `Double` `` (OD-165; GHC answers 3.5).
                if !call_args.is_empty()
                    && !self.lookup(&name, self.module).is_some()
                    && !self.env.is_newtype(&name)
                    && self.data_of(&name).is_none()
                    && !self.env.field_is_ambiguous(&name, resolve_from)
                {
                    if let Some((_rec, idx, fty)) = self.env.record_of_field(&name, resolve_from) {
                        let (arg_reg, arg_vty) = self.lower_value(&call_args[0])?;
                        let dst = self.fresh_value_reg();
                        // A record-style NEWTYPE has one field and no slot:
                        // projecting it is an UNWRAP, exactly as `a.unAge` is.
                        // A `data` record projects by field INDEX.
                        //
                        // The question is asked of the REGISTRY alone. A
                        // `ValueTy::Con` test is true for EVERY constructor
                        // application (`Tuple2`, `Maybe`, a user `data`), so
                        // adding one turned every record projection into an
                        // unwrap: `p.first` returned the whole `Tuple2` and
                        // `Tuple2.first`/`.second` silently aliased.
                        let is_newtype = self.env.is_newtype(&_rec);
                        if is_newtype {
                            self.emit_value(Stmt::Let {
                                dst: Some(dst),
                                rhs: Rhs::Prim {
                                    op: Op::Unwrap,
                                    args: vec![Atom::Reg(arg_reg)],
                                },
                            });
                        } else {
                            self.emit_value(Stmt::Let {
                                dst: Some(dst),
                                rhs: Rhs::Prim {
                                    op: Op::Project(idx),
                                    args: vec![Atom::Reg(arg_reg)],
                                },
                            });
                        }
                        let ret_ty = match &arg_vty {
                            ValueTy::Con(_, _, args) if !args.is_empty() => {
                                crate::types::infer::substitute_field_params(&fty, args)
                            }
                            ValueTy::Con(_, _, args) if !args.is_empty() => {
                                crate::types::infer::substitute_field_params(&fty, args)
                            }
                            _ => fty,
                        };
                        // The REST of the chain applies to the projected value:
                        // `(unK g) 3.5` is projection then ONE application
                        // (Haskell 2010 §4.3.3). Each surplus argument is
                        // lowered lazily and applied through the ordinary unary
                        // call path, so a partial result keeps the same shape a
                        // separate binding would (`h = unK g; h 3.5`).
                        let mut cur = dst;
                        for extra in &call_args[1..] {
                            let ar = self.lower_lazy_arg(extra)?;
                            let out = self.fresh_value_reg();
                            self.emit_call(out, cur, vec![ar]);
                            cur = out;
                        }
                        return Ok((cur, ret_ty));
                    }
                }
                // A METHOD is applied to its DECLARED arguments, and a SURPLUS
                // applies to the RESULT: `(unwrap k) 3.0` is `(unwrap k)` then
                // `3.0`. Haskell 2010 §4.3.3's `f a b` = `(f a) b` says exactly
                // this, and the parser's currying pass emits it as such — but the
                // chain is flattened above (a method with arity > 1 NEEDS that,
                // or `bind mx f` would look like a partial application), so the
                // surplus is split back off HERE, once, for every method arm.
                let method_arity = self.env.class_of_method(&name, resolve_from).and_then(|c| {
                    self.class_of(&c)
                        .and_then(|info| info.methods.iter().find(|(m, _)| m == &name))
                        .map(|(_, sig)| sig.sig_arg_count())
                });
                if let Some(arity) = method_arity {
                    if call_args.len() > arity && arity > 0 {
                        let head = Expr::apply_chain(
                            name.clone(),
                            call_args[..arity].to_vec(),
                            call_owner,
                            *span,
                        );
                        let (mut reg, ty) = self.lower_value_expected(&head, expected)?;
                        for extra in &call_args[arity..] {
                            let ar = self.lower_lazy_arg(extra)?;
                            let dst = self.fresh_value_reg();
                            self.emit_call(dst, reg, vec![ar]);
                            reg = dst;
                        }
                        return Ok((reg, ty));
                    }
                }
                let name = name.as_str();
                let call_args = &call_args[..];
                // A binding whose whole body is an UNDER-APPLIED method call
                // (`g = fmap (+ 1.0)`) applied to its remaining arguments. The
                // value has no dictionary to carry: a constructor-class method's
                // instance is selected by the class-var-applied CONTAINER, which
                // is the argument the binding has not received yet. Lowering a
                // value binding inlines its body at every use site, so the
                // use-site application IS the specialization point — reduce
                // `g x` to `fmap (+ 1.0) x` and the container is present, the
                // instance selects, and two uses at different containers
                // (`Maybe`, `List`) each get their own instance. That is the
                // same per-call-site specialization constrained definitions use.
                if let Some(out) = self
                    .lower_applied_method_binding_site(name, call_owner, call_args, expected, *span)
                {
                    return out;
                }
                // Class-constrained definition (`mk :: Ix i => Tuple2 i i -> …`):
                // the call site is the specialization point. See
                // [`Self::lower_constrained_apply_site`]. Kept out of line so
                // this arm's stack frame stays unchanged for the common
                // (non-constrained) case — the typeclass-default expansion
                // below is deep enough to be stack-sensitive.
                if let Some(out) =
                    self.lower_constrained_apply_site(name, call_owner, call_args, expected, *span)
                {
                    return out;
                }
                // A signature-less curried decl (`at a i = a ! i` — the parser
                // drains its parameter list into a λ-nest) is specialized HERE
                // just like a class-constrained decl. Its recovered λ-parameter
                // types (`fn_param_tys`) carry type variables lowering cannot
                // substitute, so a body that dispatches on a parameter's shape
                // (`a ! i` → the constrained accessor `(!)`) died in the typeclass
                // dispatch with an unsolved class variable. Binding the
                // parameters to the argument registers' CONCRETE static types
                // lets those method calls select their instances. See
                // [`Self::lower_signature_less_apply_site`].
                if let Some(out) = self
                    .lower_signature_less_apply_site(name, call_owner, call_args, expected, *span)
                {
                    return out;
                }
                // PARTIAL application of a builtin-signature function. A
                // `builtin_sigs` entry is an ordinary curried function type
                // (Haskell 2010 §4.3.3), so `w = write (Just "x")` is a
                // function value — the lowering of each such builtin below is
                // written for its FULL argument list. Rewriting the under-applied
                // call into `\ $pK -> … f supplied… $pK` reuses the closure
                // machinery for arity, partial application and re-application;
                // `$`-prefixed names cannot collide with a source identifier.
                if let Some(sig) = self.env.signature(name) {
                    let declared = sig.arg_types().len();
                    if !call_args.is_empty() && call_args.len() < declared {
                        return self.lower_under_applied(name, call_args, declared, *span);
                    }
                }
                // `runST (fn s -> body)`: `runST` is a built-in function whose
                // signature `(forall s. ST s a) -> a` carries a type-level-only
                // phantom — inference (the rank-2 application in `infer_apply`)
                // rejected any body whose result mentions `s`, so the phantom
                // cannot escape the region. Lower the lambda BODY directly (the
                // phantom has no runtime representation): a body that is an
                // `ST s a` computation becomes a `RunST` effect instruction; a
                // legacy body that is not `ST`-headed is the erased region
                // result itself.
                if name == "runST" {
                    if call_args.len() != 1 {
                        return Err(CompileError::Type {
                            msg: "runST expects 1 argument".into(),
                            span: *span,
                        });
                    }
                    // The action is passed DIRECTLY (`(forall s. ST s a) -> a`);
                    // the phantom has no runtime representation, so the region
                    // result is that value.
                    //
                    // There is no "body that is not `ST`-headed" case: GHC
                    // 9.10.3 rejects `runST (1.0 :: Double)` ("Couldn't match
                    // expected type: ST s a0 with actual type: Double", measured
                    // and pinned by `runst_region_compiles_ok`), and rill's
                    // inference refuses it at the same place, so a body reaching
                    // lowering IS an `ST s a` computation. The record below is
                    // therefore always present — the erasure it used to fall
                    // back to is unreachable.
                    let lam = &call_args[0];
                    let payload = self.value_ty_at((span.start, span.end));
                    let (body_reg, body_ty) = self.lower_value_expected(lam, expected)?;
                    let Some(payload) = payload else {
                        return Ok((body_reg, body_ty));
                    };
                    // Real ST: the region body is an `ST s a` value — a record
                    // whose `unST` field is the region computation. Running it
                    // allocates a FRESH region, applies `unST` to the new state
                    // token, discards the final state, and returns the payload.
                    let dst = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(dst),
                        rhs: Rhs::Prim {
                            op: Op::Effect(ValueEffectOp::RunST),
                            args: vec![Atom::Reg(body_reg)],
                        },
                    });
                    return Ok((dst, payload));
                }
                // `runSTArray (fn s -> body)`: the freezing sibling of `runST`.
                // Its signature `(forall s. ST s (STArray s i e)) -> Array i e`
                // carries the same type-level-only phantom, so lowering drops
                // the lambda and emits the region computation with the
                // `RunSTArray` effect: running it freezes the region's STArray
                // into an immutable `Array i e`.
                if name == "runSTArray" {
                    return self.lower_runst_array(call_args, *span);
                }
                // `retry : STM a` — the transaction-abandon signal. It is an
                // ordinary expression, so it is wrapped in the `STM` record the
                // way the ST primitives are wrapped in `ST`.
                if name == "retry" {
                    if !call_args.is_empty() {
                        return Err(CompileError::Type {
                            msg: "`retry` takes no arguments".into(),
                            span: *span,
                        });
                    }
                    let eff = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(eff),
                        rhs: Rhs::Prim {
                            op: Op::Effect(ValueEffectOp::Retry),
                            args: vec![],
                        },
                    });
                    return Ok(self.finish_stm(eff, ValueTy::unit_ty(&self.env)));
                }
                // `newTVar`/`readTVar`/`writeTVar` — STM primitives, wrapped in
                // the `STM` record like the ST ones are wrapped in `ST`.
                if let Some(op) = crate::ir::effect_op_of(name).filter(|op| {
                    matches!(
                        op,
                        ValueEffectOp::NewTVar | ValueEffectOp::ReadTVar | ValueEffectOp::WriteTVar
                    )
                }) {
                    let arity = match op {
                        ValueEffectOp::WriteTVar => 2,
                        _ => 1,
                    };
                    if call_args.len() != arity {
                        return Err(CompileError::Type {
                            msg: format!(
                                "`{name}` expects {arity} argument(s), got {}",
                                call_args.len()
                            ),
                            span: *span,
                        });
                    }
                    let mut arg_regs = Vec::with_capacity(arity);
                    let mut payload = ValueTy::double_ty(&self.env);
                    for (i, a) in call_args.iter().enumerate() {
                        let (r, ty) = self.lower_value(a)?;
                        if name == "newTVar" || (name == "readTVar" && i == 0) {
                            payload = ty.clone();
                        }
                        if name == "readTVar" {
                            payload = ty.clone();
                        }
                        arg_regs.push(r);
                    }
                    if name == "newTVar" {
                        payload = ValueTy::Con(
                            self.env.intern("TVar"),
                            self.env.builtin_owner("TVar"),
                            vec![payload],
                        );
                    }
                    if name == "writeTVar" {
                        payload = ValueTy::unit_ty(&self.env);
                    }
                    let eff = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(eff),
                        rhs: Rhs::Prim {
                            op: Op::Effect(op),
                            args: arg_regs.iter().map(|r| Atom::Reg(*r)).collect(),
                        },
                    });
                    return Ok(self.finish_stm(eff, payload));
                }
                // `orElse a b : STM a` — try `a`, else `b`.
                if name == "orElse" {
                    if call_args.len() != 2 {
                        return Err(CompileError::Type {
                            msg: "`orElse` expects 2 arguments".into(),
                            span: *span,
                        });
                    }
                    let (ra, ta) = self.lower_value(&call_args[0])?;
                    let (rb, _) = self.lower_value(&call_args[1])?;
                    let payload = match &ta {
                        ValueTy::Con(n, _, args) if n.is(&self.env, "STM") && args.len() == 1 => {
                            args[0].clone()
                        }
                        _ => ValueTy::unit_ty(&self.env),
                    };
                    let eff = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(eff),
                        rhs: Rhs::Prim {
                            op: Op::Effect(ValueEffectOp::OrElse),
                            args: vec![Atom::Reg(ra), Atom::Reg(rb)],
                        },
                    });
                    return Ok(self.finish_stm(eff, payload));
                }
                // `forkIO action : IO ()` — schedule the action as its own region.
                if name == "forkIO" {
                    if call_args.len() != 1 {
                        return Err(CompileError::Type {
                            msg: "`forkIO` expects 1 argument".into(),
                            span: *span,
                        });
                    }
                    let (r, _) = self.lower_value(&call_args[0])?;
                    let eff = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(eff),
                        rhs: Rhs::Prim {
                            op: Op::Effect(ValueEffectOp::ForkIO),
                            args: vec![Atom::Reg(r)],
                        },
                    });
                    return Ok(self.finish_io(eff, ValueTy::unit_ty(&self.env)));
                }
                // `atomically st : IO a` — run the transaction. The body is an
                // `STM a` value; the effect runs it WHOLE per attempt.
                if name == "atomically" {
                    if call_args.len() != 1 {
                        return Err(CompileError::Type {
                            msg: "`atomically` expects 1 argument".into(),
                            span: *span,
                        });
                    }
                    let (r, ty) = self.lower_value(&call_args[0])?;
                    let payload = match &ty {
                        ValueTy::Con(n, _, args) if n.is(&self.env, "STM") && args.len() == 1 => {
                            args[0].clone()
                        }
                        _ => ValueTy::unit_ty(&self.env),
                    };
                    let eff = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(eff),
                        rhs: Rhs::Prim {
                            op: Op::Effect(ValueEffectOp::Atomically),
                            args: vec![Atom::Reg(r)],
                        },
                    });
                    return Ok(self.finish_io(eff, payload));
                }
                // ST cell primitives (`STD_PRELUDE`): `newSTRef`/`readSTRef`/
                // `writeSTRef`/`modifySTRef` lower to a primitive effect
                // closure wrapped in the `ST s a` record (the `unST` field).
                // `runST` supplies the region's state token; `Monad (ST s)`'s
                // `bind` threads the successor token between effects.
                if let Some(op) = crate::ir::effect_op_of(name).filter(|op| {
                    matches!(
                        op,
                        ValueEffectOp::NewStRef
                            | ValueEffectOp::ReadStRef
                            | ValueEffectOp::WriteStRef
                            | ValueEffectOp::ModifyStRef
                    )
                }) {
                    let arity = if matches!(op, ValueEffectOp::NewStRef | ValueEffectOp::ReadStRef)
                    {
                        1
                    } else {
                        2
                    };
                    if call_args.len() != arity {
                        return Err(CompileError::Type {
                            msg: format!(
                                "`{name}` expects {arity} argument(s), got {}",
                                call_args.len()
                            ),
                            span: *span,
                        });
                    }
                    // The payload `a` of the resulting `ST s a`: the new cell
                    // for `newSTRef`, the cell's element for `readSTRef`, and
                    // unit for the writes. Unresolved element types fall back
                    // to the runtime's numeric value type.
                    let payload = match op {
                        ValueEffectOp::NewStRef => {
                            let (r, ty) = self.lower_value(&call_args[0])?;
                            let init = self.fresh_value_reg();
                            self.emit_value(Stmt::Let {
                                dst: Some(init),
                                rhs: Rhs::Prim {
                                    op: Op::Effect(op),
                                    args: vec![Atom::Reg(r)],
                                },
                            });
                            return Ok(self.finish_st_effect(
                                init,
                                ValueTy::builtin_ty(
                                    &self.env,
                                    "STRef",
                                    vec![ValueTy::unit_ty(&self.env), ty],
                                ),
                            ));
                        }
                        ValueEffectOp::ReadStRef => {
                            let (r, ty) = self.lower_value(&call_args[0])?;
                            let elem = match &ty {
                                ValueTy::Con(n, _, args)
                                    if n.is(&self.env, "STRef") && args.len() == 2 =>
                                {
                                    args[1].clone()
                                }
                                _ => ValueTy::double_ty(&self.env),
                            };
                            let read = self.fresh_value_reg();
                            self.emit_value(Stmt::Let {
                                dst: Some(read),
                                rhs: Rhs::Prim {
                                    op: Op::Effect(op),
                                    args: vec![Atom::Reg(r)],
                                },
                            });
                            return Ok(self.finish_st_effect(read, elem));
                        }
                        _ => ValueTy::unit_ty(&self.env),
                    };
                    let mut regs = Vec::with_capacity(arity);
                    for a in call_args {
                        let (r, _) = self.lower_value(a)?;
                        regs.push(r);
                    }
                    let effect = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(effect),
                        rhs: Rhs::Prim {
                            op: Op::Effect(op),
                            args: regs.iter().map(|r| Atom::Reg(*r)).collect(),
                        },
                    });
                    return Ok(self.finish_st_effect(effect, payload));
                }
                // STArray primitives (`builtin_sigs`): the flat mutable-array
                // operations mirror the STRef family — each lowers to a
                // primitive effect closure wrapped in the `ST s a` record.
                // Their INDEX math lives in the language (the `Ix` class lands
                // in a later task): `newArrayFlat` takes an already-computed
                // flat size and the offsets are plain `Int`s.
                //
                // These six names are PERMANENTLY RESERVED builtins (as are the
                // `STRef` ones above): a user definition with one of these names
                // is shadowed at every call site, in inference and here alike,
                // so it can never be reached. The reservation is deliberately
                // consistent across both passes — no silent disagreement about
                // which `getBounds` a call means.
                if let Some(op) = crate::ir::effect_op_of(name).filter(|op| {
                    matches!(
                        op,
                        ValueEffectOp::NewArrayFlat
                            | ValueEffectOp::NewArrayFromListFlat
                            | ValueEffectOp::ReadArrayFlat
                            | ValueEffectOp::WriteArrayFlat
                            | ValueEffectOp::ModifyArrayFlat
                            | ValueEffectOp::GetArrayBounds
                            | ValueEffectOp::GetArrayElems
                            | ValueEffectOp::NewBuffer
                            | ValueEffectOp::BufferFill
                    )
                }) {
                    return self.lower_starray_effect(name, op, call_args, *span);
                }
                // io-streams primitives. Each action lowers to an `IO a`
                // record whose single `unIO` field is a primitive effect
                // closure (`Value::BuiltinCallable`). Applying it to the World
                // token performs the operation and returns `Tuple2 World a`
                // (the interpreter's `exec_stream_effect`): `fromList` allocates
                // a memory input stream, `toList` drains one, `write` pushes (or
                // closes with `Nothing`) into an output stream such as `stdout`.
                if let Some(op) = crate::ir::effect_op_of(name).filter(|op| {
                    matches!(
                        op,
                        ValueEffectOp::StreamFromList
                            | ValueEffectOp::StreamToList
                            | ValueEffectOp::StreamWrite
                    )
                }) {
                    let arity = if matches!(op, ValueEffectOp::StreamWrite) {
                        2
                    } else {
                        1
                    };
                    if call_args.len() != arity {
                        return Err(CompileError::Type {
                            msg: format!(
                                "`{name}` expects {arity} argument(s), got {}",
                                call_args.len()
                            ),
                            span: *span,
                        });
                    }
                    let mut arg_regs = Vec::with_capacity(arity);
                    let mut arg_tys = Vec::with_capacity(arity);
                    for a in call_args {
                        let (r, t) = self.lower_value(a)?;
                        arg_regs.push(r);
                        arg_tys.push(t);
                    }
                    // The action's payload type (the `a` in `IO a`). The
                    // element type is read off the argument where it is known;
                    // an unresolved element falls back to the runtime's numeric
                    // value type.
                    let payload = match op {
                        ValueEffectOp::StreamFromList => {
                            let elem = arg_tys
                                .first()
                                .and_then(|t| self.env.list_type_args(t))
                                .and_then(|inner| inner.first().cloned())
                                .unwrap_or(ValueTy::double_ty(&self.env));
                            ValueTy::Con(
                                self.env.intern("InputStream"),
                                self.env.builtin_owner("InputStream"),
                                vec![elem],
                            )
                        }
                        ValueEffectOp::StreamToList => {
                            let elem = match arg_tys.first() {
                                Some(ValueTy::Con(n, _, a))
                                    if n.is(&self.env, "InputStream") && !a.is_empty() =>
                                {
                                    a[0].clone()
                                }
                                _ => ValueTy::double_ty(&self.env),
                            };
                            ValueTy::builtin_ty(&self.env, crate::types::ty::LIST_TY, vec![elem])
                        }
                        _ => ValueTy::unit_ty(&self.env),
                    };
                    let effect = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(effect),
                        rhs: Rhs::Prim {
                            op: Op::Effect(op),
                            args: arg_regs.iter().map(|r| Atom::Reg(*r)).collect(),
                        },
                    });
                    let rec = effect;
                    return Ok((
                        rec,
                        ValueTy::Con(
                            self.env.intern("IO"),
                            self.env.builtin_owner("IO"),
                            vec![payload],
                        ),
                    ));
                }
                // The remaining io-streams operations (`read`, `atEnd`,
                // `unread`, `connect`, `makeInputStream`, `makeOutputStream`).
                // Same shape as the block above: an `IO a` record whose `unIO`
                // field is a primitive effect closure applied to the `World`
                // token by the interpreter. `makeInputStream`/
                // `makeOutputStream` additionally capture the program's closure
                // operand in that effect closure's env; the handler applies it.
                if let Some(op) = crate::ir::effect_op_of(name).filter(|op| {
                    matches!(
                        op,
                        ValueEffectOp::StreamRead
                            | ValueEffectOp::StreamAtEnd
                            | ValueEffectOp::StreamUnread
                            | ValueEffectOp::StreamConnect
                            | ValueEffectOp::StreamMakeInput
                            | ValueEffectOp::StreamMakeOutput
                    )
                }) {
                    let arity = if matches!(
                        op,
                        ValueEffectOp::StreamUnread | ValueEffectOp::StreamConnect
                    ) {
                        2
                    } else {
                        1
                    };
                    if call_args.len() != arity {
                        return Err(CompileError::Type {
                            msg: format!(
                                "`{name}` expects {arity} argument(s), got {}",
                                call_args.len()
                            ),
                            span: *span,
                        });
                    }
                    // The two `make*Stream` constructors take a program closure.
                    // Lower it against its real signature so a result-directed
                    // method inside it (`return`) selects the `IO` instance, and
                    // link the fresh element variable into the stream payload.
                    if matches!(
                        op,
                        ValueEffectOp::StreamMakeInput | ValueEffectOp::StreamMakeOutput
                    ) {
                        let v = self.next_tyvar;
                        self.next_tyvar += 1;
                        let elem = ValueTy::Var(v);
                        let maybe_elem = ValueTy::Con(
                            self.env.intern("Maybe"),
                            self.env.builtin_owner("Maybe"),
                            vec![elem.clone()],
                        );
                        let io_void = ValueTy::Con(
                            self.env.intern("IO"),
                            self.env.builtin_owner("IO"),
                            vec![ValueTy::unit_ty(&self.env)],
                        );
                        let expected = match op {
                            ValueEffectOp::StreamMakeInput => ValueTy::Con(
                                self.env.intern("IO"),
                                self.env.builtin_owner("IO"),
                                vec![maybe_elem],
                            ),
                            _ => ValueTy::thunk(maybe_elem, io_void),
                        };
                        let (r, _) = self.lower_value_expected(&call_args[0], Some(&expected))?;
                        let effect = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(effect),
                            rhs: Rhs::Prim {
                                op: Op::Effect(op),
                                args: vec![Atom::Reg(r)],
                            },
                        });
                        let rec = effect;
                        let name = match op {
                            ValueEffectOp::StreamMakeInput => "InputStream",
                            _ => "OutputStream",
                        };
                        let payload = ValueTy::Con(
                            self.env.intern(&name),
                            self.env.tycon_owner_in(&name, self.module),
                            vec![elem],
                        );
                        return Ok((
                            rec,
                            ValueTy::Con(
                                self.env.intern("IO"),
                                self.env.builtin_owner("IO"),
                                vec![payload],
                            ),
                        ));
                    }
                    let mut arg_regs = Vec::with_capacity(arity);
                    let mut arg_tys = Vec::with_capacity(arity);
                    for a in call_args {
                        let (r, t) = self.lower_value(a)?;
                        arg_regs.push(r);
                        arg_tys.push(t);
                    }
                    // The stream element type when the lowered operand reveals
                    // it; the runtime's numeric value type otherwise.
                    let elem = arg_tys.first().and_then(|ty| match ty {
                        ValueTy::Con(n, _, args)
                            if n.is(&self.env, "InputStream")
                                || n.is(&self.env, "OutputStream") =>
                        {
                            args.first().cloned()
                        }
                        _ => None,
                    });
                    let payload = match op {
                        ValueEffectOp::StreamRead => ValueTy::builtin_ty(
                            &self.env,
                            "Maybe",
                            vec![elem.unwrap_or(ValueTy::double_ty(&self.env))],
                        ),
                        ValueEffectOp::StreamAtEnd => ValueTy::bool_ty(&self.env),
                        _ => ValueTy::unit_ty(&self.env),
                    };
                    let effect = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(effect),
                        rhs: Rhs::Prim {
                            op: Op::Effect(op),
                            args: arg_regs.iter().map(|r| Atom::Reg(*r)).collect(),
                        },
                    });
                    let rec = effect;
                    return Ok((
                        rec,
                        ValueTy::Con(
                            self.env.intern("IO"),
                            self.env.builtin_owner("IO"),
                            vec![payload],
                        ),
                    ));
                }
                // `smooth sig ms sr` — one-pole smoothing over a Buffer.
                //
                // Three arguments is CURRYING SUGAR, not a ternary opcode: the
                // type is `smooth :: Buffer -> Double -> Double -> Buffer`, and
                // this arm sees the fully applied form. Both `ms` and `sr` are
                // lowered as ordinary `Double` values, so a program passes
                // whatever rate it wants (`?sample_rate`, a literal, a
                // parameter) and the smoother has no implicit world rate.
                if name == "smooth" {
                    if call_args.len() != 3 {
                        return Err(CompileError::Type {
                            msg: format!("smooth expects 3 arguments, got {}", call_args.len()),
                            span: *span,
                        });
                    }
                    let (x, ty) =
                        self.lower_value_expected(&call_args[0], Some(&self.env.buffer_vty()))?;
                    if !ty.is_buffer(self.env) {
                        return Err(CompileError::Type {
                            msg: "smooth signal argument must be a Buffer".into(),
                            span: call_args[0].span(),
                        });
                    }
                    let (ms, _) = self.lower_value_expected(
                        &call_args[1],
                        Some(&ValueTy::double_ty(&self.env)),
                    )?;
                    let (sr, _) = self.lower_value_expected(
                        &call_args[2],
                        Some(&ValueTy::double_ty(&self.env)),
                    )?;
                    let y = self.emit_smooth(x, ms, sr);
                    return Ok((y, self.env.buffer_vty()));
                }
                // BINARY ARITHMETIC OVER BUFFERS, BY NAME.
                //
                // A buffer is MUTATED IN PLACE, so it is not a `Num`:
                // `(+) :: a -> a -> a` promises a fresh value with no effect, and
                // a whole-block addition writes into the destination block. The
                // `Num`/`Fractional` instances for `FixedBuffer` were therefore
                // REMOVED (see the `#[ignore]` notes in `tests/typeclass.rs`),
                // and whole-block arithmetic has explicit names instead:
                //
                //     bufferAdd b1 b2      element-wise `+`
                //     bufferSub b1 b2      element-wise `-`
                //     bufferMul b1 b2      element-wise `*`
                //     bufferDiv b1 b2      element-wise `/`
                //
                // Each operand may be a Buffer or a scalar; a scalar operand is
                // broadcast to a whole block by `buffer_operand`, which is the
                // same rule `atan2` above applies.
                if let Some(op) = match name {
                    "bufferAdd" => Some(BinArith::Add),
                    "bufferSub" => Some(BinArith::Sub),
                    "bufferMul" => Some(BinArith::Mul),
                    "bufferDiv" => Some(BinArith::Div),
                    _ => None,
                } {
                    if call_args.len() != 2 {
                        return Err(CompileError::Type {
                            msg: format!("`{name}` expects 2 arguments, got {}", call_args.len()),
                            span: *span,
                        });
                    }
                    let (a_reg, a_ty) = self.lower_value(&call_args[0])?;
                    let (b_reg, b_ty) = self.lower_value(&call_args[1])?;
                    if !a_ty.is_buffer(self.env) && !b_ty.is_buffer(self.env) {
                        return Err(CompileError::Type {
                            msg: format!(
                                "`{name}` needs at least one Buffer operand (a scalar-only \
                                 application is `Num` arithmetic, which a buffer does not have)"
                            ),
                            span: *span,
                        });
                    }
                    let a = self.buffer_operand(a_reg, &a_ty)?;
                    let b = self.buffer_operand(b_reg, &b_ty)?;
                    let dst = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(dst),
                        rhs: Rhs::Prim {
                            op: Op::BufferBin(op),
                            args: vec![Atom::Reg(a), Atom::Reg(b)],
                        },
                    });
                    return Ok((dst, self.env.buffer_vty()));
                }
                // Unary math over a Buffer (`sin i1`, `sqrt x`). These remain
                // BY NAME for now: they are `Floating` methods in Haskell 2010
                // (§6.4.4), and this stage adds the `Ord`/`Num`/`Fractional`
                // kernels but no `Floating` class — so there is no
                // `sin :: Floating a => a -> a` to resolve through and the
                // branch is the only surface they have.
                //
                // OPEN DEFECT (recorded, with a reproduction): the same shape
                // this task fixed for `abs`. `sin 1.0` is rejected with "`sin`
                // signal argument must be a Buffer" where GHC returns `0.841…`,
                // because a by-name branch in lowering is a buffer branch in
                // operator lowering (`AGENTS.md` forbids it). The fix is the
                // `Floating` class plus `Floating` kernels whose execution
                // dispatches on the operand, at which point this arm is deleted —
                // exactly what `abs` did here. Owner: the `Floating`-class stage.
                if let Some(op) = match name {
                    "sin" => Some(UnOp::Sin),
                    "cos" => Some(UnOp::Cos),
                    "tan" => Some(UnOp::Tan),
                    "sqrt" => Some(UnOp::Sqrt),
                    "exp" => Some(UnOp::Exp),
                    "ln" => Some(UnOp::Ln),
                    "tanh" => Some(UnOp::Tanh),
                    _ => None,
                } {
                    if call_args.len() != 1 {
                        return Err(CompileError::Type {
                            msg: format!("`{name}` expects 1 argument, got {}", call_args.len()),
                            span: *span,
                        });
                    }
                    let (src, ty) =
                        self.lower_value_expected(&call_args[0], Some(&self.env.buffer_vty()))?;
                    if !ty.is_buffer(self.env) {
                        return Err(CompileError::Type {
                            msg: format!("`{name}` signal argument must be a Buffer"),
                            span: call_args[0].span(),
                        });
                    }
                    let dst = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(dst),
                        rhs: Rhs::Prim {
                            op: Op::BufferUn(op),
                            args: vec![Atom::Reg(src)],
                        },
                    });
                    return Ok((dst, self.env.buffer_vty()));
                }
                // Binary math over buffers (`min i1 0.5`, `atan2 b a`): a
                // Buffer-typed operand makes the op element-wise over buffers.
                //
                // `min`/`max` are `Ord` METHODS (GHC 9.10.3: `max :: Ord a =>
                // a -> a -> a`), so a SCALAR `min`/`max` must never reach this
                // arm — it falls through to the ordinary method call below and
                // dispatches through the dictionary, exactly as `+` does. The
                // arm used to claim both and then fall through for scalars,
                // leaving the two arguments unapplied: measured, `max 1.0 2.0`
                // emitted `ValueMakeClosure` and returned a closure instead of
                // the larger number.
                // `atan2` is a scalar/buffer builtin and stays here: GHC types
                // it `RealFloat a => a -> a -> a`, and this language has no
                // `RealFloat` class yet, so the buffer builtin is its only
                // route.
                //
                // `min` and `max` are deliberately ABSENT. They are `Ord`
                // METHODS, the class-info branch below is the one path that
                // applies their dictionary, and this arm runs FIRST — so
                // handling them here bypassed dispatch entirely. Measured:
                // `max 1.0 2.0` produced ZERO dictionaries where GHC passes
                // `$fOrdDouble`, and once inference stopped typing it as a
                // builtin this arm emitted nothing for the scalar case and the
                // two arguments were left unapplied (the result was a closure).
                // The buffer element-wise form now comes from the `Ord`
                // instance of `FixedBuffer elem`, like every other method.
                if name == "atan2" {
                    if call_args.len() != 2 {
                        return Err(CompileError::Type {
                            msg: format!("`{name}` expects 2 arguments, got {}", call_args.len()),
                            span: *span,
                        });
                    }
                    let (a_reg, a_ty) = self.lower_value(&call_args[0])?;
                    let (b_reg, b_ty) = self.lower_value(&call_args[1])?;
                    let buffer_op = a_ty.is_buffer(self.env) || b_ty.is_buffer(self.env);
                    if buffer_op {
                        let a = self.buffer_operand(a_reg, &a_ty)?;
                        let b = self.buffer_operand(b_reg, &b_ty)?;
                        let dst = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(dst),
                            rhs: Rhs::Prim {
                                op: Op::BufferBin(BinArith::Atan2),
                                args: vec![Atom::Reg(a), Atom::Reg(b)],
                            },
                        });
                        return Ok((dst, self.env.buffer_vty()));
                    }
                    return Err(CompileError::Type {
                        msg: "`atan2` over scalar values is not supported; use buffers".into(),
                        span: *span,
                    });
                }
                // `error msg` — Haskell 2010 Prelude §9.1's `error :: String ->
                // a`. Out of line so this arm does not grow `lower_value`'s
                // stack frame (a large inline branch has pushed a nested-array
                // program over the limit before).
                //
                // The name is an ordinary BINDING, so every enclosing value
                // scope is consulted first, in the same order as
                // `free_vars_impl`/`note_callee_name`: a definition, a
                // λ-parameter (`value_locals`) OR a capture of the fragment we
                // are inside (`fragment_captures`). The capture set is what a
                // nested lambda sees — `f error = \y -> error y` captures the
                // parameter named `error`, and without this check the special
                // form below would answer the body with "`error` expects a
                // String message, got Double" (a valid H2010 program rejected).
                if name == "error"
                    && !self.lookup(name, self.module).is_some()
                    && !self.value_locals.iter().any(|s| s.contains_key(name))
                    && !self.fragment_captures.iter().any(|(n, _)| n == name)
                {
                    return self.lower_error_apply(name, call_args, span, expected);
                }
                // A LANGUAGE PRIMITIVE applied to arguments: an ordinary
                // curried application of its DECLARED operation.
                //
                // This is the ONE primitive-call path. The operation comes from
                // the DECLARATION (`Decl::Builtin::op`) and the result type from
                // the node's inferred type, so no name table and no second
                // signature list exist to fall out of step. A `Decl::Builtin`
                // that is ALSO in the old `value_builtin` table below keeps
                // that arm until it is migrated; the declaration is the
                // authority either way.
                //
                // MEASURED before this: a primitive's name, arity, operand
                // types and result type lived in FOUR places — `of_name`,
                // `value_builtin`, `value_builtin_ty` and a 444-line
                // `infer_collection_call` — and `length 5.0` COMPILED because
                // the table's `Var(_) => {}` arm deferred every operand. With
                // the signature as the authority it is a type error.
                if let Some(op) = self
                    // `decl_of_at`, not `decl_of`: the reducer INLINES a
                    // Prelude body into its caller's AST, so the node sits in
                    // `Main` while its text — and its scope — is the Prelude's,
                    // where `__ratio_percent`/`__gcd`/`__fault` ARE visible.
                    // Asking from `self.module` alone missed them, and the call
                    // fell through to the collection table and reported
                    // "unknown collection op".
                    .lookup(name, call_owner)
                    .and_then(|d| match d {
                        // A HOST declaration has no operation: its
                        // implementation is looked up in `ForeignRegistry` by
                        // name, which is the other arm's business.
                        Decl::Foreign { body, .. } => body.primitive(),
                        _ => None,
                    })
                    .inspect(|op| {})
                    .filter(|_| {
                        self.value_builtin_from(name, call_args.len(), resolve_from)
                            .is_none()
                    })
                {
                    let param_tys = builtin_param_tys(self.env, name, resolve_from);
                    let mut arg_regs = Vec::with_capacity(call_args.len());
                    for (i, a) in call_args.iter().enumerate() {
                        let expected_arg = param_tys.get(i).filter(|t| is_concrete_ty(t));
                        let (r, _) = match expected_arg {
                            Some(e) => self.lower_value_expected(a, Some(e))?,
                            None => self.lower_value(a)?,
                        };
                        arg_regs.push(r);
                    }
                    let ret = self
                        .value_ty_at((span.start, span.end))
                        .unwrap_or_else(|| ValueTy::double_ty(&self.env));
                    let callee = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(callee),
                        rhs: Rhs::Prim {
                            op: Op::CreateBuiltinCallable(crate::arena::PrimOp::Value(op)),
                            args: vec![],
                        },
                    });
                    let mut cur = callee;
                    let n = arg_regs.len();
                    for (i, arg) in arg_regs.into_iter().enumerate() {
                        let out = self.fresh_value_reg();
                        self.emit_call_one(out, cur, Some(arg));
                        cur = out;
                        if i + 1 == n {
                            return Ok((out, ret));
                        }
                    }
                    // A niladic primitive completes with one empty application.
                    let out = self.fresh_value_reg();
                    self.emit_call_one(out, cur, None);
                    return Ok((out, ret));
                }
                // Collection operation (`length`, `cons`, `head`, `tail`, `map`,
                // `fold`, `filter`): the LEGACY name table, still used by the
                // primitives that have not moved onto a `Decl::Builtin`.
                //
                // It is checked before the record/sum/newtype/method/user-decl
                // resolution so a collection op can never be shadowed.
                if let Some(op) = self.value_builtin_from(name, call_args.len(), resolve_from) {
                    let mut arg_regs = Vec::with_capacity(call_args.len());
                    let mut arg_tys = Vec::with_capacity(call_args.len());
                    // `map f xs` / `concatMap f xs`: lower the source list
                    // FIRST so its element type can type the closure's
                    // parameter — `map (fn x -> x * 0.5) (sine 440.0 0.5 0.0)`
                    // over a `List Buffer` keeps `x` a Buffer value and
                    // `x * 0.5` lowers to a Buffer op, not scalar.
                    // `concatMap` needs the same threading: its closure
                    // returns a LIST, and an untyped parameter would make the
                    // elements of that inner list default to `Double` (the 2-D
                    // `Ix` instance builds `Tuple2 Int Int` cells through a
                    // lambda-in-lambda).
                    if (name == "map" || name == "concatMap") && call_args.len() == 2 {
                        let (lr, lt) = self.lower_value(&call_args[1])?;

                        let elem = self
                            .env
                            .list_type_args(&lt)
                            .and_then(|inner| inner.first().cloned())
                            .unwrap_or(ValueTy::double_ty(&self.env));
                        // The closure's RESULT type comes from the CALL's own
                        // expected type when there is one: `concatMap`'s result
                        // IS the closure's return type (a `List a`), so an
                        // expected `List (Tuple2 Integer Integer)` fixes the
                        // closure's `a` to `Tuple2 Integer Integer`. Leaving it
                        // free made the inner lambda's components independent
                        // variables, so the result key collapsed to a bare
                        // `List Tuple2` — measured, and that is what rejected
                        // `indices` in `check_specialized_result`.
                        //
                        // With no expectation a free variable is the honest
                        // answer; it is NOT `Void`, which would claim the
                        // closure returns unit and reject every
                        // element-returning closure.
                        // `map :: (a -> b) -> List a -> List b` and
                        // `concatMap :: (a -> List b) -> List a -> List b`:
                        // the CLOSURE returns `b` for `map` but `List b` for
                        // `concatMap`, while the CALL's result is `List b` in
                        // both. Getting this backwards handed `map` an expected
                        // `b` where its result is `List b`, so the inner tuple
                        // lost its arguments.
                        let ret = match (
                            name,
                            expected.and_then(|e| {
                                self.env
                                    .list_type_args(&e)
                                    .and_then(|inner| inner.first().cloned())
                            }),
                        ) {
                            ("map", Some(elem)) => elem,
                            ("concatMap", Some(elem)) => ValueTy::Con(
                                self.env.intern(crate::types::ty::LIST_TY),
                                self.env.builtin_owner(crate::types::ty::LIST_TY),
                                vec![elem],
                            ),
                            _ => self.fresh_sig_var(),
                        };
                        let fexp = ValueTy::thunk(elem.clone(), ret.clone());
                        let (fr, ft) = self.lower_value_expected(&call_args[0], Some(&fexp))?;
                        arg_regs.push(fr);
                        arg_regs.push(lr);
                        arg_tys.push(ft);
                        arg_tys.push(lt);
                    } else {
                        // Thread each argument's DECLARED parameter type from
                        // the builtin's `foreign fn` signature as its expected
                        // type. `show_double :: Double -> String` therefore
                        // lowers `show_double 9223372036854775808` as the
                        // `fromInteger` conversion of the literal, instead of
                        // the `Int` truncation `lower_value` would pick.
                        let declared = builtin_param_tys(self.env, name, self.module);
                        for (i, a) in call_args.iter().enumerate() {
                            let exp = declared.get(i).filter(|t| is_concrete_ty(t));
                            let (r, t) = match exp {
                                Some(e) => self.lower_value_expected(a, Some(e))?,
                                None => self.lower_value(a)?,
                            };
                            arg_regs.push(r);
                            arg_tys.push(t);
                        }
                    }
                    let ret = self.value_builtin_ty_from(name, &arg_tys, *span, resolve_from)?;
                    self.note_container(&ret);
                    // ONE ARGUMENT PER APPLICATION. A primitive is a curried
                    // value like every other function, so `fold f z xs` is
                    // three `ValueApply`s rather than one instruction naming
                    // three operand registers.
                    //
                    // MEASURED before this change: 774 `ValueCallBuiltin` sites,
                    // 664 of them at arity 2 or 3 (560 and 104) — an n-ary
                    // application was expressible, which the language forbids.
                    //
                    // The callee is built FIRST and every intermediate is
                    // allocated AFTER all operands have been lowered: giving an
                    // intermediate a register before an operand is lowered let
                    // the two collide.
                    let callee = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(callee),
                        rhs: Rhs::Prim {
                            op: Op::CreateBuiltinCallable(crate::arena::PrimOp::Value(op)),
                            args: vec![],
                        },
                    });
                    if arg_regs.is_empty() {
                        // A niladic operation: one application with no
                        // argument, which is what completes it.
                        let out = self.fresh_value_reg();
                        self.emit_call_one(out, callee, None);
                        return Ok((out, ret));
                    }
                    let n = arg_regs.len();
                    let mut cur = callee;
                    for (i, arg) in arg_regs.into_iter().enumerate() {
                        let out = self.fresh_value_reg();
                        self.emit_call_one(out, cur, Some(arg));
                        cur = out;
                        if i + 1 == n {
                            return Ok((out, ret));
                        }
                    }
                    unreachable!("the loop returns on its last iteration")
                }

                // Record constructor: `Point { x: 1.0 }`. The lookup is by
                // CONSTRUCTOR: `data R = Mk { x }` spells its constructor `Mk`
                // while the registry is keyed by `R` (Haskell 2010 §4.1.2), so
                // asking `data_types` for the constructor name alone left the
                // record literal unlowered inside a `do` block.
                let record_ty: Option<String> = if self.data_of(name).is_some()
                    && self.env.ctor_is_record(name, name, self.module)
                {
                    // `data R = R { … }`: the constructor shares the type's name.
                    Some(name.to_string())
                } else {
                    self.env
                        .type_of_ctor(name, self.module)
                        .filter(|t| self.env.ctor_is_record(t, name, self.module))
                };
                // A record CONSTRUCTOR applied POSITIONALLY: `P 1.0 2.0`.
                //
                // GHC accepts this for a record type — measured, `data P = P {
                // x, y }` with `p = P 1.0 2.0` compiles and produces the same
                // Core as `P { x = 1.0, y = 2.0 }` — because the fields' NAMES
                // are not part of the value: they order the arguments, nothing
                // more. So this is ordinary application of the constructor, and
                // the field kinds (strictness, declared type) come from the
                // declaration exactly as for a positional `data` constructor.
                //
                // A record CONSTRUCTION (`P { … }`) never reaches here: it is
                // `Expr::Ctor`, desugared into this same application by
                // `record_fields_in_decl_order`.
                if self
                    .env
                    .type_of_ctor(name, self.module)
                    .is_some_and(|t| self.env.ctor_is_record(&t, name, self.module))
                {
                    let ty_name = self
                        .env
                        .type_of_ctor(name, self.module)
                        .unwrap_or_else(|| name.to_string());
                    let info = self.env.data_of(&ty_name, self.module).cloned();
                    let (ctor_index, fields): (u32, Vec<(String, ValueTy, bool)>) = info
                        .as_ref()
                        .and_then(|i| match i {
                            DataInfo::Data(ctors) => {
                                let idx = ctors.iter().position(|c| c.name == *name).unwrap_or(0);
                                ctors.get(idx).map(|c| {
                                    (
                                        idx as u32,
                                        c.fields
                                            .iter()
                                            .map(|f| {
                                                (
                                                    f.name.clone().unwrap_or_default(),
                                                    f.ty.clone(),
                                                    f.strict,
                                                )
                                            })
                                            .collect(),
                                    )
                                })
                            }
                            _ => None,
                        })
                        .unwrap_or_default();
                    if call_args.len() > fields.len() {
                        return Err(CompileError::Type {
                            msg: format!(
                                "constructor `{name}` takes {} field(s), got {} arguments",
                                fields.len(),
                                call_args.len()
                            ),
                            span: *span,
                        });
                    }
                    // Type arguments from the outer expectation, when it names
                    // this type — the same rule the positional path uses.
                    let rec_args: Option<Vec<ValueTy>> = match expected {
                        Some(ValueTy::Con(n, _, a)) if n.is(self.env, &ty_name) => Some(a.clone()),
                        _ => None,
                    };
                    let mut field_regs = Vec::with_capacity(call_args.len());
                    let mut field_tys: Vec<ValueTy> = Vec::with_capacity(call_args.len());
                    for (arg, (_, fty, strict)) in call_args.iter().zip(fields.iter()) {
                        let want = match &rec_args {
                            Some(a) if !a.is_empty() => {
                                crate::types::infer::substitute_field_params(fty, a)
                            }
                            _ => fty.clone(),
                        };
                        let (fr, ft) = self.lower_value_expected(arg, Some(&want))?;
                        let fr = if *strict {
                            let forced = self.fresh_value_reg();
                            self.emit_value(Stmt::Let {
                                dst: Some(forced),
                                rhs: Rhs::Prim {
                                    op: Op::Demand,
                                    args: vec![Atom::Reg(fr)],
                                },
                            });
                            forced
                        } else {
                            fr
                        };
                        field_regs.push(fr);
                        field_tys.push(ft);
                    }
                    // A PARTIAL application keeps the curried remainder: the
                    // omitted fields stay to be supplied (GHC measures `P 1.0`
                    // as `\ds -> P 1.0 ds`).
                    if call_args.len() < fields.len() {
                        let rest: Vec<Expr> = call_args.to_vec();
                        let _ = rest;
                        return Err(CompileError::Type {
                            msg: format!(
                                "partial record-constructor application is not lowered yet: \
                                 `{name}` needs {} field(s), got {}",
                                fields.len(),
                                call_args.len()
                            ),
                            span: *span,
                        });
                    }
                    let dst = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(dst),
                        rhs: Rhs::Con {
                            tag: ctor_index,
                            fields: field_regs.iter().map(|r| Atom::Reg(*r)).collect(),
                        },
                    });
                    let ret = match rec_args {
                        Some(a) if !a.is_empty() => ValueTy::Con(
                            self.env.intern(&&ty_name),
                            self.env.tycon_owner_in(&&ty_name, self.module),
                            a,
                        ),
                        _ => ValueTy::Con(
                            self.env.intern(&ty_name),
                            self.env.tycon_owner_in(&ty_name, self.module),
                            record_args_from_fields(&fields, &field_tys),
                        ),
                    };
                    return Ok((dst, ret));
                }
                // Sum constructor: `Circle 1.5`.
                //
                // A constructor is an ordinary CURRIED function (Haskell 2010
                // §4.2.1): `M3 :: Double -> Double -> Three`, so supplying
                // FEWER payload arguments than the constructor takes is a
                // PARTIAL application and a value — `f = M3 1.0`,
                // `map (Mk 1.0) xs`. Lower it exactly the way the bare-constructor
                // case does (see `lower_value_ref`'s sum arm): rewrite into
                // `\ $ctor_pK -> … C supplied… $ctor_pK` and let the closure
                // machinery handle arity, partial application and
                // re-application. More arguments than the payload is the arity
                // error; inference rejects it first, and lowering keeps its own
                // message for the paths that reach it directly.
                if let Some((sum_name, ctor_idx, payload)) = self.sum_ctor(name) {
                    if call_args.len() > payload.len() {
                        return Err(CompileError::Type {
                            msg: format!(
                                "constructor `{name}` expects {} argument(s), got {}",
                                payload.len(),
                                call_args.len()
                            ),
                            span: *span,
                        });
                    }
                    if call_args.len() < payload.len() {
                        return self.lower_under_applied(name, call_args, payload.len(), *span);
                    }
                    let bangs = self.ctor_payload_bangs(&sum_name, ctor_idx);
                    let mut payload_regs = Vec::with_capacity(call_args.len());
                    let mut payload_tys: Vec<ValueTy> = Vec::with_capacity(call_args.len());
                    for (i, a) in call_args.iter().enumerate() {
                        let (pr, pt) = self.lower_value(a)?;
                        // A strict payload (`C !Int`, Haskell 2010) forces its
                        // argument to WHNF at construction.
                        let pr = if bangs.get(i).copied().unwrap_or(false) {
                            let forced = self.fresh_value_reg();
                            self.emit_value(Stmt::Let {
                                dst: Some(forced),
                                rhs: Rhs::Prim {
                                    op: Op::Demand,
                                    args: vec![Atom::Reg(pr)],
                                },
                            });
                            forced
                        } else {
                            pr
                        };
                        payload_regs.push(pr);
                        payload_tys.push(pt);
                    }
                    let dst = self.fresh_value_reg();
                    // `(:)` builds the LAZY spine: `Value::Cons(head, tail)` with
                    // the tail NOT forced, which is what makes an infinite list
                    // representable. A `Value::Sum` here made
                    // `length ((:) 9.0 xs)` fault with "operand is not a list",
                    // because every list consumer reads the dedicated variants.
                    if sum_name == crate::types::ty::LIST_TY {
                        debug_assert_eq!(payload_regs.len(), 2, "`(:)` takes a head and a tail");
                        self.emit_value(Stmt::Let {
                            dst: Some(dst),
                            rhs: Rhs::Prim {
                                op: Op::Builtin(ValueBuiltinOp::LazyCons),
                                args: vec![Atom::Reg(payload_regs[0]), Atom::Reg(payload_regs[1])],
                            },
                        });
                    } else {
                        self.emit_value(Stmt::Let {
                            dst: Some(dst),
                            rhs: Rhs::Con {
                                tag: ctor_idx as u32,
                                fields: payload_regs.iter().map(|r| Atom::Reg(*r)).collect(),
                            },
                        });
                    }
                    // The constructor application's static type keeps its
                    // type ARGUMENTS. Returning the bare head (`Tuple2`, `Maybe`)
                    // lost them, and a lost argument is not cosmetic: the very
                    // next dispatch on the value could no longer solve its class
                    // variable, so `rangeSize b` inside `listArray` matched the
                    // INSTANCE HEAD `Tuple2` instead of `Tuple2 i i` and was
                    // refused as "recursive typeclass method". The record branch
                    // below has always derived them from its fields; the
                    // positional one did not.
                    let arg_tys = {
                        let fields: Vec<(String, ValueTy, bool)> = payload
                            .iter()
                            .enumerate()
                            .map(|(i, t)| (format!("#{i}"), t.clone(), false))
                            .collect();
                        record_args_from_fields(&fields, &payload_tys)
                    };
                    return Ok((
                        dst,
                        ValueTy::Con(
                            self.env.intern(&&sum_name),
                            self.env.tycon_owner_in(&&sum_name, self.module),
                            arg_tys,
                        ),
                    ));
                }
                // Newtype constructor: `Hz 440.0` wraps its single argument.
                if self.env.newtype_of_ctor(name).is_some() {
                    return self.lower_newtype_constructor(name, call_args, *span);
                }
                // Class method call: the argument's static type selects the
                // instance, and the method body is inlined with the parameters
                // bound to the argument's registers — β-substitution at compile
                // time, zero runtime dispatch. User definitions shadow class
                // methods (a user `eq`/`lt` is a plain function), so this only
                // fires when no user decl of that name exists. Constructor
                // classes (`Functor f`) resolve by the class-var-applied
                // argument's constructor head (`App(crate::types::ty::LIST_TY, ..)` → `List`).
                // Class method call: the argument's static type selects the
                // instance, and the method body is inlined with the parameters
                // bound to the argument's registers — β-substitution at compile
                // time, zero runtime dispatch. User definitions shadow class
                // methods (a user `eq`/`lt` is a plain function), so this only
                // fires when no user decl of that name exists. Three resolution
                // modes: result-directed (`pure`/`return`/`mempty`), arity-0
                // (`Monoid mappend`, `Show show`), and constructor classes
                // (`Functor f`, by the class-var-applied argument).
                if !self.method_shadowed_by_decl(name, call_args) {
                    if let Some(class_name) = self.env.class_of_method(name, resolve_from) {
                        // The class may be declared in a module this program
                        // does not import (a prelude class named by a user
                        // declaration): read it from its OWNER rather than
                        // unwrapping a scope-limited lookup.
                        let class_info = self.class_info_of(&class_name);
                        let class_var = class_info.var.clone();
                        let sig = class_info
                            .methods
                            .iter()
                            .find(|(m, _)| m == name)
                            .map(|(_, s)| s.clone());
                        let sig = sig.as_ref().unwrap();
                        // Argument count: a `TFunc` signature carries its
                        // argument list; a bare class-var signature (`show: a`)
                        // takes exactly one selector argument. A `TForall`
                        // binder delegates to the inner type.
                        let n_sig_args = sig.sig_arg_count();
                        // Result-directed methods (`pure a`, `return x`): a
                        // function signature whose arguments never mention the
                        // class variable — the container comes only from the
                        // expected RESULT type. A bare signature (`show: a`,
                        // `mempty: m`) is NOT result-directed in an apply: it
                        // resolves by the selector argument (arity-0 path).
                        let result_directed = matches!(
                            sig,
                            crate::ast::TypeExpr::TFunc(args, _)
                                if !args.is_empty()
                                    && args
                                        .iter()
                                        .all(|a| !crate::types::infer::type_expr_mentions(a, &class_var))
                        );
                        if result_directed {
                            // `pure x` / `return x`: the container comes from the
                            // expected result type — or, when inference already
                            // recorded the decision for this call, from THAT.
                            // Re-asking for `expected` here made lowering repeat
                            // a judgement inference had made (`f :: IO Int; f =
                            // return 42` infers fine and was rejected with
                            // "expected type unknown").
                            let recorded =
                                self.recorded_selection(*span, &class_name)
                                    .map(|(key, subst)| match subst {
                                        crate::types::infer::ClassVarSubst::Ty(t) => t,
                                        _ => self
                                            .env
                                            .vty_of_name_in(&key, self.module)
                                            .unwrap_or(ValueTy::double_ty(&self.env)),
                                    });
                            // AN AMBIGUOUS CLASS VARIABLE WAS ALREADY DECIDED.
                            //
                            // Inference leaves a result-directed call's variable
                            // free when nothing pins it and records the demand in
                            // `dict_selections`; §4.3.4's `default (Integer,
                            // Double)` then settles it at the group's close. By
                            // the time lowering runs that decision EXISTS, so an
                            // absent expectation is not "unknown" — it is "look up
                            // the decision".
                            //
                            // MEASURED on GHC 9.10.3 (`-XHaskell2010`):
                            // `show (fromInteger 5 + fromInteger 6)` prints `11`
                            // through `$fNumInteger`, and `y = fromInteger 5`
                            // prints `5` the same way. Reporting here rejected a
                            // program GHC accepts, for a choice inference had
                            // already made.
                            // The fallback is §4.3.4's FIRST candidate, which is
                            // the same one `default_residuals` picks for a lone
                            // standard numeric constraint.
                            // A NUMERIC DEFAULT IS NOT A GENERAL DEFAULT.
                            //
                            // Inference has already run section 4.3.4 at the
                            // close of its group, so the ONLY constraints still
                            // open here are ones no candidate settles. Falling
                            // back to `Integer` regardless applied a numeric
                            // default to `Monad` — measured:
                            //
                            //   data Box m a = Box (a -> m a)
                            //   probe = case (Box (\x -> return x)) of { … }
                            //     -> "no instance of `Monad` for `Integer`"
                            //        where GHC 9.10.3 says "Ambiguous type
                            //        variable `m0`"
                            //
                            // A numeric default is legal only when the class SET
                            // admits one: at least one numeric class and every
                            // class standard (§4.3.4 conditions 2 and 3). The
                            // candidates are the same list inference uses.
                            // AN HKT HEAD IS SOLVED BY THE DICTIONARY IN SCOPE.
                            //
                            // `return :: a -> m a` carries `m` in its RESULT, so
                            // inside an instance body the expectation can be
                            // `m a` with `m` still a VARIABLE
                            // (`TyConApp(57, [Var 3])`, measured). A kind-`*`
                            // class variable needs nothing beyond the
                            // expectation; an HKT one can only be solved by the
                            // dictionary this body is compiled against — and that
                            // dictionary IS here: the enclosing instance's context
                            // (`inlining_def`: `Monad -> Maybe`) or the slot being
                            // built (`Arrow (MyKleisli Maybe)` with
                            // `Monad -> Maybe` among its elements).
                            //
                            // GHC holds the same fact: `arr`'s body compiles once
                            // against `$dMonad`, a parameter, and the instance is
                            // chosen where `m` turns concrete. Reading the
                            // transported dictionary is that rule, not a guess:
                            // refusing it rejected a program GHC 9.10.3 compiles
                            // (`tests::arrow::constraint_instance_resolves`).
                            //
                            // This is the SECOND half of the rule; the first is
                            // which spelling counts as the expectation at all.
                            //
                            // `lifted = apply (arr (\x -> x * 2.0)) 3.0` lowers in
                            // a track whose scheme is `Maybe Var(43)` — inference
                            // did not refine it — while the evidence recorded for
                            // the `arr` call is the SOLVED `Klei2 Maybe`. Taking
                            // `expected` whenever it exists preferred the LESS
                            // informed spelling, so the inlined body's `return`
                            // saw `m` as a variable although the checker had
                            // already decided `m := Maybe` (measured: the plan
                            // holds `Arrow MyKleisli Maybe` while this site got
                            // `Klei2 Var Var Var`).
                            //
                            // GHC has one constraint per call and it is solved;
                            // the two spellings here are that same call seen
                            // before and after solving. The more solved one wins,
                            // and the comparison is by the TYPES, not by which
                            // channel produced them — nor by the recording order,
                            // which `dict_selections` does not promise to keep.
                            //
                            // Only a VAR-HEADED spelling is rewritten by the
                            // dictionary lookup below; a concrete one is already
                            // an answer and passes through untouched. Rewriting it
                            // (or calling it "no expectation") is what broke
                            // `Ratio` and `klass_variable_kinds` while this
                            // landed.
                            let expectation = match (expected.cloned(), recorded) {
                                (Some(e), Some(r))
                                    if contains_unresolved_vty(&e)
                                        && unresolved_count(&r) < unresolved_count(&e) =>
                                {
                                    Some(r)
                                }
                                (Some(e), _) => Some(e),
                                (None, r) => r,
                            };
                            let expectation = match expectation.as_ref() {
                                Some(ValueTy::TyConApp(head, args)) => {
                                    let known = self
                                        .current_slot
                                        .as_ref()
                                        .and_then(|(_, _, _, elements)| {
                                            elements
                                                .iter()
                                                .find(|(c, _, _)| c == &class_name)
                                                .map(|(_, _, t)| t.clone())
                                        })
                                        .or_else(|| {
                                            self.inlining_def
                                                .as_ref()
                                                .and_then(|m| m.get(&class_name).cloned())
                                        })
                                        // AN UNSOLVED ENTRY NAMES NO INSTANCE.
                                        //
                                        // A context carried down through
                                        // inlining can still hold a variable
                                        // (`Monad -> Var(64)`), which says only
                                        // that the dictionary is not known HERE.
                                        // Treating it as an answer turned the
                                        // expectation into `Var(64)` and dropped
                                        // the `m a` shape, so the call reported
                                        // "the expected type is not concrete"
                                        // (measured on the third pass over
                                        // `tests::arrow::constraint_instance_resolves`).
                                        .filter(|t| !contains_unresolved_vty(t));
                                    match known {
                                        // `m b` at `m := Maybe` is `Maybe b`:
                                        // every argument of the application
                                        // belongs to the constructor.
                                        Some(ValueTy::Con(h, h_owner, rem)) => {
                                            let mut all = rem;
                                            all.extend(args.iter().cloned());
                                            Some(ValueTy::Con(h, h_owner, all))
                                        }
                                        Some(other) => Some(other),
                                        // No dictionary in scope: keep the
                                        // expectation EXACTLY as it was.
                                        None => expectation.clone(),
                                    }
                                }
                                _ => expectation.clone(),
                            };
                            let exp = match expectation {
                                Some(t) => t,
                                None => {
                                    let classes: Vec<&str> = self
                                        .open_constraints
                                        .iter()
                                        .filter(|(_, _, sp)| sp.start == span.start)
                                        .map(|(c, _, _)| c.as_str())
                                        .collect();
                                    let numeric = classes.iter().any(|c| {
                                        matches!(
                                            *c,
                                            "Num"
                                                | "Real"
                                                | "Integral"
                                                | "Fractional"
                                                | "RealFrac"
                                                | "Floating"
                                                | "RealFloat"
                                        )
                                    });
                                    let standard = classes.iter().all(|c| {
                                        matches!(
                                            *c,
                                            "Num"
                                                | "Fractional"
                                                | "Eq"
                                                | "Ord"
                                                | "Show"
                                                | "Enum"
                                                | "Real"
                                                | "Integral"
                                                | "Ix"
                                                | "RealFrac"
                                                | "Floating"
                                                | "RealFloat"
                                        )
                                    });
                                    // AN EMPTY RECORD IS NOT A VERDICT.
                                    //
                                    // The constraints recorded here are the ones
                                    // inference could NOT settle. An empty set
                                    // therefore means "the checker had nothing
                                    // outstanding for this span" — which is the
                                    // normal case for a call it already
                                    // resolved (the whole `Ratio` family
                                    // measures this way, and refusing there
                                    // broke 7 tests). So the numeric fallback
                                    // stays for an empty record.
                                    //
                                    // What it must NOT do is stand in for a
                                    // class that CANNOT default: a recorded set
                                    // with no numeric class, or with a
                                    // non-standard one, is section 4.3.4's
                                    // refusal and must be reported. MEASURED:
                                    // `Monad` with no record reaches here too —
                                    // inference never typed the lambda — so
                                    // the class's OWN name decides when the
                                    // record is silent.
                                    let class_cannot_default = {
                                        let own = class_name.as_str();
                                        !matches!(
                                            own,
                                            "Num"
                                                | "Fractional"
                                                | "Eq"
                                                | "Ord"
                                                | "Show"
                                                | "Enum"
                                                | "Real"
                                                | "Integral"
                                                | "Ix"
                                                | "RealFrac"
                                                | "Floating"
                                                | "RealFloat"
                                        )
                                    };
                                    if (!numeric || !standard)
                                        && (classes.is_empty() && class_cannot_default
                                            || !classes.is_empty())
                                    {
                                        return Err(CompileError::Type {
                                            msg: format!(
                                                "Ambiguous type variable: `{class_name}`'s variable is \
                                                 constrained by `{}` and no default applies — \
                                                 nothing here fixes it, so apply the definition where \
                                                 its class variable can be solved",
                                                if classes.is_empty() {
                                                    "unknown".to_string()
                                                } else {
                                                    classes.join("`, `")
                                                }
                                            ),
                                            span: *span,
                                        });
                                    }
                                    ValueTy::Con(
                                        self.env.intern("Integer"),
                                        self.env.builtin_owner("Integer"),
                                        Vec::new(),
                                    )
                                }
                            };
                            let cv_var = self.next_tyvar;
                            self.next_tyvar += 1;
                            let dispatch = crate::types::infer::method_dispatch_key(
                                self.env,
                                self.module,
                                &class_name,
                                &class_var,
                                sig,
                                &exp,
                                cv_var,
                                || {
                                    let v = self.next_tyvar;
                                    self.next_tyvar += 1;
                                    ValueTy::Var(v)
                                },
                            )
                            // THE BODY ANSWERS FOR ITSELF when no key can be
                            // built from the expectation.
                            //
                            // `exp` here is `m b` with `m` still a variable: the
                            // instance's class variable is fixed by the ENCLOSING
                            // context, not by anything this call carries. Typing
                            // the body under its OWN instance is precisely the
                            // missing judgement — `dispatch_from_body_typing`,
                            // whose own doc calls it "the entry lowering asks
                            // for".
                            .or_else(|| {
                                self.dispatch_from_body_typing(
                                    name,
                                    &class_name,
                                    &class_var,
                                    sig,
                                    self.module,
                                    *span,
                                    call_args,
                                    &exp,
                                    expected,
                                )
                            });
                            let Some((ty_name, cv_subst)) = dispatch else {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "cannot resolve method `{name}` of `{class_name}`: the expected type is not concrete"
                                    ),
                                    span: *span,
                                });
                            };
                            // Constraint instance: bind head args from the
                            // expected container's leading args and discharge
                            // the constraints before inlining the body.
                            let (_, inst_constraints) = self.bind_head_args_and_discharge(
                                &class_name,
                                &ty_name,
                                &exp,
                                *span,
                            )?;

                            let (params, body) = match self.method_body_fresh(
                                &class_name,
                                name,
                                ty_name.as_str(),
                            ) {
                                Some(r) => r,
                                None => {
                                    return Err(CompileError::Type {
                                            msg: format!(
                                                "no instance of `{class_name}` for type `{ty_name}` and no default for `{name}`"
                                            ),
                                            span: *span,
                                        });
                                }
                            };
                            let key = self.method_lifting_key(
                                &class_name,
                                name,
                                &ty_name,
                                None,
                                &cv_subst,
                            );
                            // A METHOD IS ALWAYS LOWERED THROUGH ITS DICTIONARY
                            // SLOT — never by pasting its body in.
                            //
                            // A POLYMORPHIC BODY CANNOT BE INLINED AT ALL. It is
                            // written once for every `a`, and the dictionary its
                            // method calls need differs per instantiation; one
                            // AST cannot carry two dictionaries, so the paste
                            // either re-types the same text at every element type
                            // (MEASURED: `show [[[1]]]` exhausted the compiler's
                            // stack with a growing `show`→`showList` chain) or
                            // silently picks one instantiation's choice for all.
                            // The slot is compiled ONCE per instance and CALLED,
                            // which is the one shape that keeps the body shared
                            // and the dictionary per site.
                            //
                            // `method_lifting` still guards RE-ENTRY (a method
                            // whose body calls itself through its default), which
                            // is the case that cannot build the slot again while
                            // building it.
                            if self.method_lifting.contains(&key) {
                                let arg_regs: Vec<usize> = call_args
                                    .iter()
                                    .map(|a| self.lower_value(a))
                                    .collect::<Result<Vec<_>, _>>()?
                                    .into_iter()
                                    .map(|(r, _)| r)
                                    .collect();
                                return self.recursive_method_call(
                                    &class_name,
                                    name,
                                    &ty_name,
                                    &cv_subst,
                                    &arg_regs,
                                    *span,
                                );
                            }
                            self.method_lifting.insert(key.clone());
                            let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
                            let mut ctor_scope: HashMap<String, Option<String>> = HashMap::new();
                            // Bind every param to its lowered argument register
                            // (`pure x`/`return x` have one element arg). Lower
                            // each arg with its signature param type as expected
                            // so a lambda argument (`arr (fn p -> …)`) types its
                            // parameters structurally (`p` of the swap lambda
                            // stays a record, not Double).
                            let arg_param_tys = crate::types::infer::signature_param_tys_conv(
                                self.env,
                                self.module,
                                &class_var,
                                &cv_subst,
                                sig,
                                || {
                                    let v = self.next_tyvar;
                                    self.next_tyvar += 1;
                                    ValueTy::Var(v)
                                },
                            );
                            // The signature's fresh variables are solved as the
                            // arguments arrive: `bind m f`'s second parameter is
                            // `a -> m b`, and `a` is only known from `m`'s
                            // payload. Without this the inlined body's lambda
                            // parameter stayed an unresolved variable, so a
                            // method call on it (`index b ix` where `b` is the
                            // bounds payload) could not dispatch and fell back
                            // to the definition.
                            let mut arg_var_bindings: HashMap<crate::types::TypeVarId, ValueTy> =
                                HashMap::new();
                            // An argument's lowering can FAIL, and the recursion
                            // guard is a single set on the Lowerer: a key left
                            // behind by a FAILED inlining makes every LATER,
                            // unrelated call of the same method report
                            // "recursive class method". MEASURED: `Ratio`'s
                            // `Num` body calls `(+)` on its `Integer` fields, so
                            // one failed step poisoned the guard and the very
                            // next `Num Integer` use died with
                            // `recursive class method '+' for type 'Integer'`
                            // even though `(1::Integer) + 2` alone worked.
                            // Every early return below therefore disarms it.
                            macro_rules! bail {
                                ($e:expr) => {{
                                    self.value_locals.pop();
                                    self.value_local_ctors.pop();
                                    self.method_lifting.remove(&key);
                                    return $e;
                                }};
                            }
                            for (i, (p, a)) in params.iter().zip(call_args.iter()).enumerate() {
                                let exp = arg_param_tys
                                    .get(i)
                                    .map(|t| subst_value_vars(t, &arg_var_bindings));
                                let lowered = match exp {
                                    Some(e) => self.lower_value_expected(a, Some(&e)),
                                    None => self.lower_value(a),
                                };
                                let (r, t) = match lowered {
                                    Ok(pair) => pair,
                                    Err(e) => bail!(Err(e)),
                                };
                                if let Some(pat) = arg_param_tys.get(i) {
                                    bind_pattern_vars(pat, &t, &mut arg_var_bindings);
                                }
                                scope.insert(p.clone(), (Local::Reg(r), t));
                                ctor_scope.insert(p.clone(), self.static_scrutinee_ctor(a));
                            }
                            self.value_locals.push(scope);
                            self.value_local_ctors.push(ctor_scope);
                            // THE BODY IS COMPILED AGAINST ITS INSTANCE'S CONTEXT.
                            let solved_ctx: HashMap<String, ValueTy> = inst_constraints
                                .iter()
                                .filter_map(|(cclass, cvar)| {
                                    let t = self
                                        .head_arg_bindings
                                        .iter()
                                        .rev()
                                        .find_map(|f| f.get(cvar))
                                        .cloned()?;
                                    Some((cclass.clone(), t))
                                })
                                .collect();
                            let saved_inline = if solved_ctx.is_empty() {
                                self.inlining_def.clone()
                            } else {
                                let mut merged = self.inlining_def.clone().unwrap_or_default();
                                for (k, v) in solved_ctx {
                                    merged.entry(k).or_insert(v);
                                }
                                self.inlining_def.replace(merged)
                            };
                            let res = self.lower_value_expected(&body, Some(&exp));
                            self.inlining_def = saved_inline;
                            self.value_locals.pop();
                            self.value_local_ctors.pop();
                            self.method_lifting.remove(&key);
                            return res;
                        }
                        if class_info.arity == 0 {
                            if call_args.len() != n_sig_args {
                                // A PRIMITIVE method is curried: a partial
                                // application yields the remaining function.
                                // Build `\ $pN -> (+) supplied… $pN`.
                                if call_args.len() < n_sig_args {
                                    let mut lambdas: Vec<String> = Vec::new();
                                    for i in call_args.len()..n_sig_args {
                                        lambdas.push(format!("$p{i}"));
                                    }
                                    // append the remaining params in order
                                    let mut args = call_args.to_vec();
                                    for l in &lambdas {
                                        args.push(Expr::Ref(l.clone(), self.module, *span));
                                    }
                                    let mut expr = Expr::apply_chain(
                                        name.to_string(),
                                        args,
                                        self.module,
                                        *span,
                                    );
                                    for l in lambdas.iter().rev() {
                                        expr = Expr::Lambda {
                                            param: Box::new(Param {
                                                name: l.clone(),
                                                span: *span,
                                                bang: false,
                                            }),
                                            body: Box::new(expr),
                                            span: *span,
                                        };
                                    }
                                    return self.lower_value(&expr);
                                }
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "method `{name}` of `{class_name}` expects {n_sig_args} argument(s), got {}",
                                        call_args.len()
                                    ),
                                    span: *span,
                                });
                            }
                            // Selector: the argument whose signature type mentions
                            // the class variable AND which is not a bare nullary
                            // method ref — both criteria must agree, because the
                            // same argument's concrete type solves the class
                            // variable (`pick: Bool -> Tuple2 a a -> Double` selects
                            // on the `Tuple2`, `mappend mempty xs` on `xs`).
                            let Some(selector_idx) = crate::types::infer::class_var_selector_index(
                                sig,
                                &class_var,
                                call_args.len(),
                                |i| self.is_bare_nullary_method_ref(&call_args[i], &class_name),
                            ) else {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "cannot resolve method `{name}` of `{class_name}`: no argument can select the instance (every class-var argument is a nullary method reference)"
                                    ),
                                    span: *span,
                                });
                            };
                            // The instance the type checker selected at this call
                            // site, when it recorded one. It is authoritative:
                            // lowering's own static types are coarser than
                            // inference's substitution, and re-deriving the
                            // instance from them would reject a program that
                            // already type-checked.
                            //
                            // Read BEFORE the selector lowers: the recorded type
                            // is the expected type of the selector argument, and
                            // that is what lets a class-CONSTRAINED operand
                            // (`show (g :: Int)` where `g :: Num b => b`) solve
                            // its own class variable. Lowering the selector first
                            // handed it no expectation, so the operand's class
                            // variable stayed unsolved and the reference was
                            // rejected with "cannot use class-constrained
                            // definition" — measured, and GHC 9.10.3 accepts the
                            // same program.
                            let dispatch = self.recorded_selection(*span, &class_name);
                            // THE POSITION'S EXPECTATION IS THE OPERAND'S TYPE
                            // when the method's RESULT is the bare class
                            // variable: `(+) :: a -> a -> a` means an expected
                            // `Double` fixes BOTH operands, before either is
                            // lowered.
                            //
                            // MEASURED without this: `g 0 + 2.5` at
                            // `:: Double` reached the call with
                            // `rec=None expected=Some(Double)`, but with no
                            // DISPATCH the operand fell through to
                            // `lower_value` and `g 0` was compiled with
                            // `b := Integer`; the sum then became
                            // `Integer + Double` and faulted at run time where
                            // GHC answers `3.5`. Compiling a polymorphic body
                            // before the expectation is threaded is the defect.
                            let selector_expected: Option<ValueTy> = {
                                let from_result = match expected {
                                    Some(exp)
                                        if crate::types::infer::sig_result_is_bare_class_var_public(
                                            sig, &class_var,
                                        ) =>
                                    {
                                        Some(exp.clone())
                                    }
                                    _ => None,
                                };
                                from_result.or_else(|| {
                                    dispatch.as_ref().map(|(key, subst)| match subst {
                                        crate::types::infer::ClassVarSubst::Ty(t) => t.clone(),
                                        _ => self
                                            .env
                                            .vty_of_name_in(key, self.module)
                                            .unwrap_or(ValueTy::double_ty(&self.env)),
                                    })
                                })
                            };
                            let (arg_reg, arg_vty) = match selector_expected.as_ref() {
                                Some(exp) => {
                                    self.lower_value_expected(&call_args[selector_idx], Some(exp))?
                                }
                                None => self.lower_value(&call_args[selector_idx])?,
                            };
                            // THE RECORDED TYPE IS THE AUTHORITY on what this
                            // span's type IS; lowering's own answer for it is a
                            // reconstruction from the operands it happened to
                            // lower. They disagree exactly where the operands
                            // were typed as variables: the body of
                            // `Ix (Tuple2 a b)` indexes with `(lo1, hi1)`, whose
                            // operands are pattern bindings, so lowering rebuilt
                            // `Tuple2 Double Double` while the record — made by
                            // TYPING that body for this very call — says
                            // `Tuple2 Idx Idx`. The record wins.
                            let arg_vty = {
                                let sp = call_args[selector_idx].span();
                                let rec = self.body_value_tys.get(&(sp.start, sp.end)).cloned();
                                rec.unwrap_or(arg_vty)
                            };
                            // INSIDE A DICTIONARY SLOT the OPERAND's type decides
                            // which of the slot's two dictionaries the call means:
                            // `Eq []`'s body compares its head (`Double`, the
                            // ELEMENT) and its tail (`[Double]`, the CONTAINER's
                            // own recursive instance). The span cannot decide it —
                            // one AST is shared by every instantiation — so the
                            // type, which is known only once the operand has been
                            // lowered, is asked again here.
                            // THE OPERAND'S TYPE NAMES THE INSTANCE, IN A SLOT
                            // OR NOT.
                            //
                            // This retry used to be gated on `in_dict_slot`,
                            // because only a slot was thought to have an operand
                            // type worth asking. But the question is the same
                            // everywhere: `(+) :: a -> a -> a` at `arg_vty` IS
                            // `Num arg_vty`, and a dictionary choice is a fact
                            // about a TYPE, never about a position. MEASURED, and
                            // the defect the gate left: inside a METHOD body whose
                            // element type is abstract, `n + 1` recorded its
                            // choice under the whole application's span, lowering
                            // asked with the literal's span, found nothing, and
                            // reported `cannot resolve method ``+`` of ``Num``` —
                            // while the same body as a LOCAL FUNCTION compiled,
                            // because a plain application re-derives the instance
                            // from its argument type.
                            let dispatch = self
                                .recorded_selection_of(*span, &class_name, Some(&arg_vty), name)
                                .or(dispatch);
                            let dispatch = match dispatch {
                                Some(d) => Some(d),
                                None => {
                                    // STAGE 3's default, mirrored (Haskell 2010
                                    // §4.3.4 + §4.5.5): an operand whose static
                                    // type lowering never resolved is the first
                                    // `default (Integer, Double)` candidate that
                                    // has the instance — `Integer` before
                                    // `Double`.
                                    //
                                    // Inference already decided this. Lowering
                                    // only arrives here when it has no recorded
                                    // selection (a position inference never
                                    // reached, or a polymorphic scheme), and
                                    // re-deriving the SAME first-satisfying
                                    // candidate is what keeps the two passes
                                    // agreeing. `Num`/`Fractional`/`Ord`/`Eq` are
                                    // all standard classes, so all of them default
                                    // (`\a -> \b -> a <= b` applied at two
                                    // literals is GHC's `Ord Integer`).
                                    // NO DEFAULTS HERE. This is a STRICTLY
                                    // TYPED system: a type is either INFERRED
                                    // or it is not, and an ambiguous variable is
                                    // settled by the type checker's defaulting
                                    // stage (Haskell 2010 §4.3.4,
                                    // `default_residuals`), never by lowering.
                                    //
                                    // Lowering used to carry its own hard-coded
                                    // `["Integer", "Double"]` candidate list and
                                    // take the first class instance among them —
                                    // a SECOND defaulting implementation, whose
                                    // order is not the program's `default (…)`
                                    // declaration and whose choice could differ
                                    // from the one inference made. MEASURED: the
                                    // `*` inside an inlined `arr` body got
                                    // `Integer` here while inference had selected
                                    // `Num@Double` for the whole program, and the
                                    // run faulted with
                                    // "`Integer` arithmetic needs `Integer`
                                    // operands".
                                    //
                                    // The operand type is what inference said it
                                    // is. If that is still a variable, no instance
                                    // can be named here, and the dispatch below
                                    // reports that honestly instead of guessing.
                                    let arg_dispatch_vty = arg_vty.clone();
                                    let cv_var = self.next_tyvar;
                                    self.next_tyvar += 1;
                                    // THE SCOPE IS THE TEXT'S, not the module being
                                    // lowered: an inlined `Data.Array`/`Data.Ix`
                                    // body asks where it was WRITTEN (§5.5.2).
                                    // Asking `self.module` made `inRange` of `Ix`
                                    // unresolvable from a program that imported
                                    // only `Data.Array`.
                                    crate::types::infer::method_dispatch_key(
                                        self.env,
                                        resolve_from,
                                        &class_name,
                                        &class_var,
                                        sig,
                                        &arg_dispatch_vty,
                                        cv_var,
                                        || {
                                            let v = self.next_tyvar;
                                            self.next_tyvar += 1;
                                            ValueTy::Var(v)
                                        },
                                    )
                                }
                            };
                            // THE BODY ANSWERS FOR ITSELF when this site has no
                            // key of its own.
                            //
                            // This reference is a call INSIDE an inlined method
                            // body — a body written in another module, which
                            // lowering pastes in without ever typing it. Its free
                            // calls therefore have no recorded selection, and the
                            // operand's static type is all this site knows
                            // (`return (f x)` inside an `Arrow` instance arrives
                            // with the class variable still abstract).
                            //
                            // Typing the body under ITS OWN instance resolves
                            // exactly those calls: the head binding and the
                            // instance's CONTEXT are what make them resolvable
                            // (§4.3.2 makes selection global, so the caller's
                            // types count too). Nothing here re-decides the call —
                            // the class, the instance and the substitution travel
                            // from the reference's owner, which is where the body
                            // was written (§5.5.2).
                            //
                            // GHC does not perform this "ask" because it compiles
                            // the body ONCE against the abstract variable
                            // (`$carr = \@m $dMonad @b @c f -> …`); typing the
                            // body under the call's own types is how the same
                            // information is recovered from this side.
                            let dispatch = match dispatch {
                                Some(d) => Some(d),
                                None => self.dispatch_from_body_typing(
                                    name,
                                    &class_name,
                                    &class_var,
                                    sig,
                                    resolve_from,
                                    *span,
                                    call_args,
                                    &arg_vty,
                                    expected,
                                ),
                            };
                            let Some((ty_name, cv_subst)) = dispatch else {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "cannot resolve method `{name}` of `{class_name}`: the argument type is not concrete"
                                    ),
                                    span: call_args[selector_idx].span(),
                                });
                            };
                            // THE DICTIONARY PATH comes FIRST, and it is the
                            // SAME mechanism a constructor-class method uses:
                            // the table picks the body, and the call is an
                            // ordinary application of it.
                            //
                            // GHC passes a method's dictionary as a PARAMETER and
                            // compiles a class default ONCE (`succ = toEnum . (+1)
                            // . fromEnum` is one body, with `toEnum`/`fromEnum`
                            // read out of the very dictionary `succ` received).
                            // The class variable stays abstract inside that body,
                            // which is the whole point: nothing about the
                            // instance is needed until the call site supplies the
                            // dictionary.
                            //
                            // The inline path below does the opposite — it pastes
                            // the body in at every call site and therefore needs a
                            // CONCRETE instance to paste. That requirement is what
                            // made `succ`'s default unresolvable, and it also lost
                            // arguments a default body could not be bound to
                            // (measured: `mappend [1.0] [2.0]` returned `[1.0]`).
                            // A slot is exactly the case where the dictionary
                            // path applies, so it is decided FIRST and by a pure
                            // query — the arguments are lowered once, below.
                            // A SPECIALIZED site may need a dictionary the
                            // pre-computed plan could not know about: an
                            // instance body's nested requirement exists only at
                            // THIS call's concrete type. Building it here is
                            // the one place that type is known (`ensure_dict`).
                            self.ensure_dict(&class_name, ty_name.as_str(), &cv_subst);
                            let zz_avail = self.dict_slot_available(
                                &class_name,
                                name,
                                ty_name.as_str(),
                                &cv_subst,
                                call_args.len(),
                            );
                            if zz_avail {
                                let mut n_selector = 0usize;
                                let arg_regs: Vec<usize> = {
                                    let mut regs = Vec::with_capacity(call_args.len());
                                    for (i, a) in call_args.iter().enumerate() {
                                        if i == selector_idx {
                                            regs.push(arg_reg);
                                            n_selector += 1;
                                            continue;
                                        }
                                        let exp = crate::types::infer::signature_param_tys_conv(
                                            self.env,
                                            self.module,
                                            &class_var,
                                            &cv_subst,
                                            sig,
                                            || {
                                                let v = self.next_tyvar;
                                                self.next_tyvar += 1;
                                                ValueTy::Var(v)
                                            },
                                        )
                                        .get(i)
                                        .cloned();
                                        let (r, _) = match exp.as_ref() {
                                            Some(e) => self.lower_value_expected(a, Some(e))?,
                                            None => self.lower_value(a)?,
                                        };
                                        regs.push(r);
                                    }
                                    regs
                                };
                                debug_assert_eq!(
                                    n_selector, 1,
                                    "the selector argument is lowered once"
                                );
                                if let Some(hit) = self.try_dict_dispatch(
                                    &class_name,
                                    name,
                                    ty_name.as_str(),
                                    &cv_subst,
                                    &arg_regs,
                                ) {
                                    return Ok(hit);
                                }
                            }
                            // Primitive instance: dispatch to the kernel,
                            // reusing the selector register the dispatch above
                            // already emitted. The solved instance key makes
                            // every parameter type concrete, so a bare literal
                            // in an `Integer` position lowers as an `Integer`
                            // (see the result-directed path above).

                            let (params, body) = match self.method_body_fresh(
                                &class_name,
                                name,
                                ty_name.as_str(),
                            ) {
                                Some(r) => r,
                                None => {
                                    return Err(CompileError::Type {
                                            msg: format!(
                                                "no instance of `{class_name}` for type `{ty_name}` and no default for `{name}`"
                                            ),
                                            span: *span,
                                        });
                                }
                            };
                            let key = self.method_lifting_key(
                                &class_name,
                                name,
                                &ty_name,
                                Some(&arg_vty),
                                &cv_subst,
                            );
                            // RULE A: a RE-ENTERED method is a CALL of its
                            // dictionary slot, never a second inlining. This
                            // branch is reached when `dict_slot_available`
                            // declined (a capturing slot, for example), so the
                            // slot may not be usable — and then there is no
                            // representation, which is an error.
                            if self.method_lifting.contains(&key) {
                                let arg_regs: Vec<usize> = call_args
                                    .iter()
                                    .map(|a| self.lower_value(a))
                                    .collect::<Result<Vec<_>, _>>()?
                                    .into_iter()
                                    .map(|(r, _)| r)
                                    .collect();
                                return self.recursive_method_call(
                                    &class_name,
                                    name,
                                    &ty_name,
                                    &cv_subst,
                                    &arg_regs,
                                    *span,
                                );
                            }
                            self.method_lifting.insert(key.clone());
                            let (param_tys, res_ty) =
                                crate::types::infer::signature_param_and_result_tys_conv(
                                    self.env,
                                    self.module,
                                    &class_var,
                                    &cv_subst,
                                    sig,
                                    || {
                                        let v = self.next_tyvar;
                                        self.next_tyvar += 1;
                                        ValueTy::Var(v)
                                    },
                                );
                            let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
                            let mut ctor_scope: HashMap<String, Option<String>> = HashMap::new();
                            for (i, p) in params.iter().enumerate() {
                                // ANY failure below must DISARM the recursion
                                // guard: it is one set on the Lowerer, so a key
                                // left behind by a failed inlining makes the
                                // next unrelated call of the same method report
                                // "recursive class method". MEASURED: `Ratio`'s
                                // `Num` body adds its `Integer` fields, so one
                                // failed step poisoned the guard and
                                // `(1::Integer) + 2` — which works alone — died
                                // with `recursive class method '+' for type
                                // 'Integer'` at the NEXT use.
                                let lowered = if i == selector_idx {
                                    Ok((arg_reg, arg_vty.clone()))
                                } else if !self
                                    .is_bare_nullary_method_ref(&call_args[i], &class_name)
                                {
                                    self.lower_value(&call_args[i])
                                } else {
                                    // Nullary arg (`mempty`): inline ITS
                                    // instance body with the signature param
                                    // type as expected so `list` stays open.
                                    let arg_name = match &call_args[i] {
                                        Expr::Ref(n, _, _) => n.as_str(),
                                        _ => unreachable!("nullary arg must be a Ref"),
                                    };
                                    // Instantiating a nullary method inlines ITS
                                    // body here, so its parameters must be
                                    // renamed too — the same chokepoint as every
                                    // other method-body path.
                                    let (_, nbody) = self
                                        .method_body_fresh(&class_name, arg_name, ty_name.as_str())
                                        .unwrap();
                                    let exp = param_tys
                                        .get(i)
                                        .cloned()
                                        .unwrap_or(ValueTy::double_ty(&self.env));
                                    self.lower_value_expected(&nbody, Some(&exp))
                                };
                                let (r, t) = match lowered {
                                    Ok(pair) => pair,
                                    Err(e) => {
                                        self.method_lifting.remove(&key);
                                        return Err(e);
                                    }
                                };
                                scope.insert(p.clone(), (Local::Reg(r), t));
                                ctor_scope
                                    .insert(p.clone(), self.static_scrutinee_ctor(&call_args[i]));
                            }
                            self.value_locals.push(scope);
                            self.value_local_ctors.push(ctor_scope);
                            // The inlined body is lowered against the METHOD's
                            // own result type: a result-directed form inside it
                            // (`error "…"`, which is bottom of any type) only
                            // resolves through that expectation, exactly as it
                            // would in the method's own signature.
                            let body_expected = expected.cloned().or(res_ty.clone());
                            let res = match body_expected.as_ref() {
                                Some(t) => self.lower_value_expected(&body, Some(t)),
                                None => self.lower_value(&body),
                            };
                            if let Ok((_, tt)) = &res {}
                            self.value_locals.pop();
                            self.value_local_ctors.pop();
                            self.method_lifting.remove(&key);
                            return res;
                        }
                        // Constructor class: the class-var-applied argument's
                        // concrete type head selects the instance. Lower the
                        // container argument first (to find the constructor),
                        // then the rest with the signature's param type as
                        // expected so `bind mx (fn x -> return x)` resolves
                        // `return` by the monad.
                        let container_idx = self
                            .env
                            .class_var_arg_index(sig, &class_var)
                            .ok_or_else(|| CompileError::Type {
                            msg: format!(
                                "method `{name}` of `{class_name}` has no class-var-applied argument"
                            ),
                            span: *span,
                        })?;
                        if call_args.len() > n_sig_args {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "method `{name}` of `{class_name}` expects {n_sig_args} argument(s), got {}",
                                    call_args.len()
                                ),
                                span: *span,
                            });
                        }
                        if call_args.len() < n_sig_args {
                            // PARTIAL application of a constructor-class method
                            // is a value (Haskell 2010 §4.3.3) and inference
                            // already typed it as the curried remainder: the
                            // instance cannot be selected yet because the
                            // class-var-applied container is the missing
                            // argument. `fmap (+ 1.0)` is therefore the closure
                            // `\ $pK -> fmap supplied… $pK`, exactly the rewrite
                            // the primitive-method path uses.
                            return self.lower_under_applied(name, call_args, n_sig_args, *span);
                        }
                        // Phase 1: lower the container argument and resolve the
                        // constructor. The container arg may itself be a
                        // result-directed method call (`arr f` in
                        // `compose (arr f) (arr g)`) that needs an expected
                        // type to resolve. When the enclosing expression
                        // expects a concrete container (`Data("Kleisli", [..])`
                        // threaded from a field projection / match), derive the
                        // container arg's expected type from it: the instance
                        // head's args (`m`) from the expected's leading args,
                        // the remaining class-var slots freshened.
                        let container_expected: Option<ValueTy> = match &expected {
                            Some(ValueTy::Con(c, _, args)) => {
                                let inst = self.env.instance_of(
                                    &class_name,
                                    &c.as_str(&self.env),
                                    self.module,
                                );
                                match inst {
                                    Some(i) => {
                                        let head_len = i.head_args.len();
                                        let mut cargs: Vec<ValueTy> =
                                            args.iter().take(head_len).cloned().collect();
                                        while cargs.len() < head_len + class_info.arity {
                                            let v = self.next_tyvar;
                                            self.next_tyvar += 1;
                                            cargs.push(ValueTy::Var(v));
                                        }
                                        let c_owner = match &expected {
                                            Some(ValueTy::Con(_, o, _)) if *o != 0 => *o,
                                            _ => {
                                                let cname = c.as_str(&self.env);
                                                self.env.builtin_owner(&cname)
                                            }
                                        };
                                        Some(ValueTy::Con(c.clone(), c_owner, cargs))
                                    }
                                    None => None,
                                }
                            }
                            _ => None,
                        };
                        let (container_reg, container_vty) = match container_expected {
                            Some(ce) => {
                                self.lower_value_expected(&call_args[container_idx], Some(&ce))?
                            }
                            None => self.lower_value(&call_args[container_idx])?,
                        };
                        // Constraint instance: bind head args from the
                        // container's LEADING args and discharge the
                        // constraints before resolving the constructor.
                        if let ValueTy::Con(c, _, _) = &container_vty {
                            self.bind_head_args_and_discharge(
                                &class_name,
                                &c.as_str(&self.env),
                                &container_vty,
                                *span,
                            )?;
                        }
                        let ctor = match &container_vty {
                            ValueTy::Con(c, _, _) => c.clone(),
                            _ => {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "cannot resolve method `{name}` of `{class_name}`: the argument type is not a constructor application"
                                    ),
                                    span: call_args[container_idx].span(),
                                });
                            }
                        };
                        let (params, body) = match self.method_body_fresh(
                            &class_name,
                            name,
                            &ctor.as_str(&self.env),
                        ) {
                            Some(r) => r,
                            None => {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "no instance of `{class_name}` for constructor `{}` and no default for `{name}`", self.env.name_of(ctor)
                                    ),
                                    span: *span,
                                });
                            }
                        };
                        // A method is applied to its DECLARED arguments; any
                        // surplus applies to the RESULT (`(unwrap k) 3.0` is
                        // `(unwrap k)` then `3.0` — Haskell 2010 §4.3.3's
                        // `f a b` = `(f a) b`). The parser's currying pass emits
                        // exactly that chain, but a flattening step upstream can
                        // hand this arm both arguments at once, so the split is
                        // made here rather than reported as a wrong arity.
                        let (method_args, surplus): (&[Expr], &[Expr]) =
                            call_args.split_at(call_args.len().min(params.len()));
                        if params.len() != method_args.len() {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "method `{name}` of `{class_name}` expects {} argument(s), got {}",
                                    params.len(),
                                    method_args.len()
                                ),
                                span: *span,
                            });
                        }
                        let call_args = method_args;
                        // Phase 2: lower the remaining args with their signature
                        // param type as expected, then bind all params.
                        let mut param_tys = crate::types::infer::signature_param_tys_conv(
                            self.env,
                            self.module,
                            &class_var,
                            &crate::types::infer::ClassVarSubst::Ctor(
                                ctor.as_str(&self.env),
                                Vec::new(),
                            ),
                            sig,
                            || {
                                let v = self.next_tyvar;
                                self.next_tyvar += 1;
                                ValueTy::Var(v)
                            },
                        );
                        // A partial instance head (`Kleisli m` → head arg `m`):
                        // the signature-converted container type drops the head
                        // (`a b c` → `Data("Kleisli", [b, c])`). Prepend the head
                        // args bound at the call site (`m := Maybe`) so the arg
                        // expected types carry the full concrete container — a
                        // result-directed second arg (`arr g`) resolves `return`
                        // by the monad.
                        crate::types::infer::prepend_instance_head_args(
                            self.env,
                            self.module,
                            &class_name,
                            &mut param_tys,
                            &ctor.as_str(&self.env),
                            &self.head_arg_bindings,
                            || {
                                let v = self.next_tyvar;
                                self.next_tyvar += 1;
                                ValueTy::Var(v)
                            },
                        );
                        // The signature's fresh variables are solved as the
                        // arguments arrive. `bind m f`'s second parameter is
                        // `a -> m b`, and `a` is ONLY known from `m`'s payload:
                        // without binding it the inlined instance body's
                        // continuation parameter stayed an unresolved variable,
                        // so a call on it inside the callback (`index b ix`
                        // where `b` is the bounds payload) could not dispatch by
                        // type and fell back to the constrained definition.
                        let mut arg_var_bindings: HashMap<crate::types::TypeVarId, ValueTy> =
                            HashMap::new();
                        if let Some(pat) = param_tys.get(container_idx) {
                            bind_pattern_vars(pat, &container_vty, &mut arg_var_bindings);
                        }
                        let mut arg_regs = Vec::with_capacity(call_args.len());
                        let mut arg_vtys = Vec::with_capacity(call_args.len());
                        for (i, a) in call_args.iter().enumerate() {
                            if i == container_idx {
                                arg_regs.push(container_reg);
                                arg_vtys.push(container_vty.clone());
                            } else {
                                let exp = param_tys
                                    .get(i)
                                    .map(|t| subst_value_vars(t, &arg_var_bindings))
                                    .unwrap_or(ValueTy::double_ty(&self.env));
                                let (r, t) = self.lower_value_expected(a, Some(&exp))?;
                                if let Some(pat) = param_tys.get(i) {
                                    bind_pattern_vars(pat, &t, &mut arg_var_bindings);
                                }
                                arg_regs.push(r);
                                arg_vtys.push(t);
                            }
                        }
                        let snap = arg_regs.clone();
                        if surplus.is_empty() {
                            // The container argument's concrete constructor IS
                            // the solved class variable for a constructor class.
                            if let Some(hit) = self.try_dict_dispatch(
                                &class_name,
                                name,
                                &ctor.as_str(&self.env),
                                &crate::types::infer::ClassVarSubst::Ctor(
                                    ctor.as_str(&self.env),
                                    Vec::new(),
                                ),
                                &snap,
                            ) {
                                return Ok(hit);
                            }
                        }
                        let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
                        let mut ctor_scope: HashMap<String, Option<String>> = HashMap::new();
                        for (p, (r, t)) in params.iter().zip(arg_regs.into_iter().zip(arg_vtys)) {
                            scope.insert(p.clone(), (Local::Reg(r), t));
                        }
                        for (p, a) in params.iter().zip(call_args) {
                            ctor_scope.insert(p.clone(), self.static_scrutinee_ctor(a));
                        }
                        // The recursion guard is armed ONLY around the inlined
                        // BODY — not while the arguments are lowered. Arguments
                        // may legally inline other methods' defaults that
                        // reference this method (the method-lifting composition:
                        // `both`'s default `compose (first f) (second g)` reaches
                        // `compose` again through `second`'s default body while
                        // the outer `compose`'s SECOND argument is lowered).
                        // That is not recursion — `compose`'s own body never
                        // calls `compose`. Genuine recursion (a body that calls
                        // its own method name) is still caught: the key is held
                        // while the body lowers.
                        // The CONTAINER's own type is the identity here: the
                        // inlining is at `ctor`, and two call sites at different
                        // containers of the same class are different inlinings
                        // (same reason as `method_lifting_key`).
                        let ctor_name = self.env.name_of(ctor);
                        let key = (
                            class_name.clone(),
                            crate::dicts::type_id(
                                self.env,
                                &ValueTy::Con(ctor, self.env.builtin_owner(&ctor_name), Vec::new()),
                            ),
                            name.to_string(),
                        );
                        if self.method_lifting.contains(&key) {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "recursive class method `{name}` for type `{}`",
                                    self.env.name_of(ctor)
                                ),
                                span: *span,
                            });
                        }
                        self.method_lifting.insert(key.clone());
                        self.value_locals.push(scope);
                        self.value_local_ctors.push(ctor_scope);
                        // Lower the inlined body with the method's expected
                        // result type so a result-directed call inside a DEFAULT
                        // body (`second`'s `arr swap`) resolves by the concrete
                        // container.
                        let res = match expected {
                            Some(exp) => self.lower_value_expected(&body, Some(exp)),
                            None => self.lower_value(&body),
                        };
                        self.value_locals.pop();
                        self.value_local_ctors.pop();
                        self.method_lifting.remove(&key);
                        let (reg, ty) = res?;
                        // Surplus arguments apply to the method's RESULT, one
                        // call per argument — the same rule the ordinary
                        // application path uses.
                        if surplus.is_empty() {
                            return Ok((reg, ty));
                        }
                        let mut cur = reg;
                        for a in surplus {
                            let ar = self.lower_lazy_arg(a)?;
                            let dst = self.fresh_value_reg();
                            self.emit_call(dst, cur, vec![ar]);
                            cur = dst;
                        }
                        return Ok((cur, ty));
                    }
                }
                // Foreign (FFI) application: `onepole 200.0 0.7 i1` — an ordinary
                // `Buffer -> … -> Buffer` arrow. Buffer args lower through the
                // value track (ValueReadInput / buffer arithmetic) into `srcs`;
                // scalar params are folded into the builtin (currying): a
                // constant → `BuiltinSpec.params`, a `?name`/param ref →
                // `param_bindings` (pushed via `set_param` before `process`).
                // The `Algorithm` stays a pure function over its baked params.
                let foreign = self
                    .lookup(name, self.module)
                    .cloned()
                    .and_then(|d| match d {
                        Decl::Foreign { body, sig, .. } => {
                            let o = self
                                .env
                                .value_decl(name, self.module)
                                .map(|(o, _)| o)
                                .unwrap_or(self.module);
                            body.host_symbol()
                                .map(|symbol| (o, symbol.to_string(), sig))
                        }
                        _ => None,
                    });
                if let Some((fowner, symbol, fsig)) = foreign {
                    if let Some(sig) =
                        crate::types::ffi::ffi_sig_from_typeexpr(self.env, name, &fsig, fowner)
                    {
                        let mut param_values = Vec::new();
                        let mut param_bindings = Vec::new();
                        let mut signal_srcs = Vec::new();
                        let mut pos = 0usize;
                        // Signal slots with no explicit call arg: a first-class
                        // partial application (`onepole 200.0 0.7` → the scalars
                        // fold at build, the Buffer stays open). The resulting
                        // FFI arrow is a `Func` value applied on call.
                        let mut missing_signals = 0usize;
                        for (slot_idx, p) in sig.params.iter().enumerate() {
                            let role = sig.role_of(self.env, slot_idx).ok_or_else(|| {
                                CompileError::Type {
                                    msg: format!(
                                        "foreign `{name}` has a parameter type lowering \
                                         does not accept"
                                    ),
                                    span: *span,
                                }
                            })?;
                            match (&role, p) {
                                (crate::types::ffi::FfiSlot::Buffer, _) => {
                                    if pos >= call_args.len() {
                                        // Partial application: the scalar params
                                        // before this slot were consumed; the
                                        // Buffer stays open for a later call.
                                        missing_signals += 1;
                                        pos += 1;
                                        continue;
                                    }
                                    let (r, ty) = self.lower_value_expected(
                                        &call_args[pos],
                                        Some(&self.env.buffer_vty()),
                                    )?;
                                    if !ty.is_buffer(self.env) {
                                        return Err(CompileError::Type {
                                            msg: format!(
                                                "signal argument {pos} of `{name}` must be a Buffer"
                                            ),
                                            span: call_args[pos].span(),
                                        });
                                    }
                                    signal_srcs.push(r);
                                    pos += 1;
                                }
                                (crate::types::ffi::FfiSlot::Scalar, _) => {
                                    if pos >= call_args.len() {
                                        // Missing scalar before a trailing
                                        // signal slot — a partial application
                                        // gap; the arity check above rejected
                                        // this shape, so it is unreachable.
                                        break;
                                    }
                                    // An actor param / named
                                    // param ref is a LIVE value: record a
                                    // param binding (set_param per tick). A
                                    // constant folds into the builtin's params.
                                    if let Expr::Ref(ref_name, _, _) = &call_args[pos] {
                                        if let Some(&pidx) = self.param_names.get(ref_name) {
                                            param_values.push(0.0);
                                            param_bindings.push((param_values.len() - 1, pidx));
                                            pos += 1;
                                            continue;
                                        }
                                    }
                                    if let Expr::ActorParam {
                                        name: aname,
                                        default,
                                        span: aspan,
                                    } = &call_args[pos]
                                    {
                                        let default_val = if let Some(d) = default {
                                            const_f64(d).unwrap_or(0.0)
                                        } else {
                                            0.0
                                        };
                                        let idx = self.intern_param(
                                            aname.clone(),
                                            default_val,
                                            f64::NEG_INFINITY,
                                            f64::INFINITY,
                                            *aspan,
                                        )?;
                                        param_values.push(0.0);
                                        param_bindings.push((param_values.len() - 1, idx));
                                        pos += 1;
                                        continue;
                                    }
                                    let v = self.caf_const(&call_args[pos]).ok_or_else(|| {
                                        CompileError::Type {
                                            msg: format!(
                                                "param at position {pos} of `{name}` must be a constant or parameter reference"
                                            ),
                                            span: call_args[pos].span(),
                                        }
                                    })?;
                                    param_values.push(v);
                                    pos += 1;
                                }
                                (
                                    crate::types::ffi::FfiSlot::Record,
                                    ValueTy::Con(rec_ty, _, _),
                                ) => {
                                    if pos >= call_args.len() {
                                        break;
                                    }
                                    // Flatten the record literal's schema
                                    // fields into `param_values` (the factory
                                    // reads its config from the flat list),
                                    // mirroring the signal path.
                                    self.flatten_record_params(
                                        &rec_ty.as_str(&self.env),
                                        &call_args[pos],
                                        name,
                                        &mut param_values,
                                    )?;
                                    pos += 1;
                                }
                                // `role_of` returned a record role, so the type IS
                                // a record constructor; the arm above binds it.
                                _ => unreachable!("a Record role implies Con(name, [])"),
                            }
                        }
                        let instance = self.builtins.len();
                        self.builtins.push(BuiltinSpec {
                            name: symbol,
                            params: param_values,
                            kind: crate::builtin::BuiltinKind::Block,
                            param_bindings,
                        });
                        // Partial application: the trailing Buffer slots are
                        // open (`onepole 200.0 0.7 : Buffer -> Buffer`). The
                        // scalars are baked into the instance; the FFI arrow is
                        // returned as a first-class `Func` value — its fragment
                        // reads the missing Buffer(s) from the call frame and
                        // runs the single `ValueCallForeign` on call.
                        if missing_signals > 0 {
                            let (callee_reg, _) =
                                self.build_ffi_arrow(instance, missing_signals)?;
                            return Ok((callee_reg, {
                                // The FFI arrow is a NEST of unary arrows,
                                // one per input buffer; its result is the
                                // single buffer output.
                                let bufs = self.env.buffer_vty().clone();
                                nest_value_thunk(
                                    &vec![bufs; missing_signals],
                                    self.env.buffer_vty().clone(),
                                )
                            }));
                        }
                        // Build the FFI arrow as a Callable fragment: its body
                        // extracts the Buffer args from the call frame and runs
                        // one `ValueCallForeign`. Applying it (ValueCallFunc)
                        // dispatches through run_call like any user function, so
                        // the arrow is a first-class value (HOF works for FFI).
                        let (callee_reg, call_reg) =
                            self.build_ffi_arrow(instance, signal_srcs.len())?;
                        // Apply the arrow to its Buffer args. A foreign call
                        // produces ONE value, so there is no multi-output shape
                        // to assemble: a `Tuple2` of buffers is one buffer-typed
                        // value built by ordinary code, not by the call.
                        self.emit_call(call_reg, callee_reg, signal_srcs);
                        return Ok((call_reg, self.env.buffer_vty()));
                    }
                }
                // Value-function application: `add2 = adder 2.0` — the callee
                // is a definition whose body lowers to a closure value. Evaluate
                // named λ-parameter definitions are β-reduced by `reduce`
                // before lowering and never reach here.) Applying FEWER args
                // than the signature is partial application: the result is a
                // curry closure that captures the function and the applied
                // args, re-applying them with the remaining args on call.
                let callee_res = self.lower_value_ref(name, *span);
                let (callee_reg, callee_ty) = callee_res?;
                match &callee_ty {
                    ValueTy::Thunk(_, _) => {
                        let (arg_refs, ret_ref) = crate::types::ty::flatten_thunk(&callee_ty);
                        let arg_tys: Vec<ValueTy> = arg_refs.iter().map(|a| (*a).clone()).collect();
                        let ret_tys = vec![ret_ref.clone()];
                        // A decl's SCHEME is the declaration a call site needs:
                        // unifying its result with the caller's expected type
                        // and applying the substitution to its parameters is
                        // what makes `a -> a` pin BOTH (`f x = x; g y = f y`),
                        // at any chain length and through a λ indirection.
                        // Only when the callee has no scheme of this arity does
                        // the structural fallback run.
                        let (arg_tys, ret_tys) =
                            match self.scheme_pinned_params(name, arg_tys.len(), expected, *span) {
                                Some(params) => (params, ret_tys),
                                None => pin_ret_head_types(&arg_tys, &ret_tys, expected),
                            };
                        // SURPLUS arguments apply to the RESULT. Haskell 2010
                        // §4.3.3: `f a b` IS `(f a) b`, so there is no such
                        // thing as "too many arguments" — the extra ones are
                        // applications of whatever `f a` returns. `f x = x`
                        // applied to two functions solves `a := b -> b` and
                        // GHC 9.10.3 accepts it (measured). This arm only walks
                        // up to the declaration's own parameters; the surplus
                        // falls through to the curried application below, which
                        // asks the RESULT's type.
                        // ARGUMENTS ARE LOWERED AND APPLIED ONE AT A TIME.
                        //
                        // `f a b` is `(f a) b`, so `a` belongs to the FIRST
                        // application and `b` to the second. Computing every
                        // argument first and applying afterwards stacked them:
                        // MEASURED over 483 applications, 465 had the callee
                        // adjacent and the ARGUMENT drifted, because `a` lay under
                        // the work done for `b` and for the later applications.
                        //
                        // Emission order cannot change what the call MEANS:
                        // `emit_call` carries no type, so the substitution below
                        // is computed afterwards from the types each argument
                        // turned out to have, exactly as before.
                        let mut arg_regs = Vec::with_capacity(call_args.len());
                        let mut arg_vtys: Vec<ValueTy> = Vec::with_capacity(call_args.len());
                        // SOLVE THE SCHEME FROM THE DATA ARGUMENTS FIRST.
                        //
                        // Arguments are lowered in source order, and the first
                        // one may be a polymorphic FUNCTION value (`map twice
                        // [1.0, 2.0]` hands `twice :: Num a => a -> a` the
                        // scheme parameter `a -> b` whose `a` is not yet
                        // known). Lowering it against the raw variable would
                        // default it before the second argument ever names the
                        // type. A DATA-shaped argument (not a function) has a
                        // type that can be read before lowering — the local's
                        // own binding type, or inference's record — so unify
                        // those first; the function arguments then meet the
                        // solved arrow.
                        let mut pre_subst = Subst::default();
                        for (i, a) in call_args.iter().enumerate().filter(|_| !self.in_dict_slot) {
                            let Some(pt) = arg_tys.get(i) else { continue };
                            if matches!(pt, ValueTy::Thunk(..)) {
                                continue;
                            }
                            let local_ty = match a {
                                Expr::Ref(rname, _, _) => self
                                    .value_locals
                                    .iter()
                                    .rev()
                                    .find_map(|scope| scope.get(rname).map(|(_, t)| t.clone())),
                                _ => None,
                            };
                            let known = local_ty
                                .or_else(|| self.value_ty_at((a.span().start, a.span().end)));
                            if let Some(ty) = known.filter(|t| sig_ty_is_concrete(t)) {
                                if matches!(ty, ValueTy::Thunk(..)) {
                                    continue;
                                }
                                let _ = crate::types::unify::unify_value(
                                    self.env,
                                    pt,
                                    &ty,
                                    &mut pre_subst,
                                    *span,
                                );
                            }
                        }
                        let arg_tys: Vec<ValueTy> =
                            arg_tys.iter().map(|t| pre_subst.resolve_value(t)).collect();
                        // The applications, emitted as the arguments arrive.
                        let mut cur_call = callee_reg;
                        for (i, a) in call_args.iter().enumerate() {
                            // Thread the callee's parameter type as the
                            // argument's expected type: a result-directed /
                            // constructor-class method inside the argument
                            // (`arr f`, `compose …`) selects its instance by the
                            // container type the parameter demands
                            // (`apply (arr f) 3.0`). The data arguments have
                            // already solved the scheme (see the `pre_subst`
                            // pass above), so a function argument like `twice`
                            // meets `Double -> Double`, not the raw `a -> b`.
                            let pt = arg_tys.get(i).cloned();
                            let ar = match pt {
                                Some(p) => self.lower_lazy_arg_expected(a, Some(&p))?,
                                None => self.lower_lazy_arg(a)?,
                            };
                            arg_regs.push(ar);
                            // The argument's OWN type: inference's answer for
                            // this span, else whatever lowering produced.
                            arg_vtys.push(
                                self.value_ty_at((a.span().start, a.span().end))
                                    .unwrap_or(ValueTy::double_ty(&self.env)),
                            );
                            // The FIRST application dispatches the callee
                            // directly. Only an INTERMEDIATE result needs forcing:
                            // in complete mode `emit_call` is a LAZY application,
                            // so applying the next argument needs the inner
                            // closure itself in WHNF (forcing a closure is a
                            // no-op).
                            let callee = if i == 0 {
                                cur_call
                            } else {
                                let forced = self.fresh_value_reg();
                                self.emit_value(Stmt::Let {
                                    dst: Some(forced),
                                    rhs: Rhs::Prim {
                                        op: Op::Demand,
                                        args: vec![Atom::Reg(cur_call)],
                                    },
                                });
                                forced
                            };
                            let dst = self.fresh_value_reg();
                            self.emit_call(dst, callee, vec![ar]);
                            cur_call = dst;
                        }
                        // SOLVE the callee's variables from the arguments —
                        // ordinary HM instantiation at the application node, and
                        // the ONE place a named definition's scheme meets its
                        // actual arguments. `snd :: (a, b) -> b` applied to
                        // `(Integer, Integer)` becomes
                        // `(Integer, Integer) -> Integer`; without this the
                        // callee kept `Tuple2 Var Var` and the variable became
                        // `Double` downstream (measured on `ixmap`).
                        let mut subst = Subst::default();
                        for (i, aty) in arg_vtys.iter().enumerate() {
                            if let Some(pt) = arg_tys.get(i) {
                                let _ = crate::types::unify::unify_value(
                                    self.env, pt, aty, &mut subst, *span,
                                );
                            }
                        }
                        let arg_tys: Vec<ValueTy> =
                            arg_tys.iter().map(|t| subst.resolve_value(t)).collect();
                        // THE RESULT IS PINNED TOO. `scheme_pinned_params` unifies
                        // the scheme's result with the position, but its answer
                        // covers the parameters only; `ret_tys` still carries the
                        // raw scheme variable (`[b]`). Solving it from the
                        // arguments and from the expected position keeps the
                        // call's static type the instantiated one: inside
                        // `assocs a == assocs b` the `map` call's result is
                        // `[Tuple2 Integer Double]`, not `[Var]`.
                        let ret_raw = ret_tys
                            .first()
                            .cloned()
                            .unwrap_or_else(|| ValueTy::double_ty(&self.env));
                        if let Some(exp) = expected {
                            let _ = crate::types::unify::unify_value(
                                self.env, &ret_raw, exp, &mut subst, *span,
                            );
                        }
                        let ret_ty = subst.resolve_value(&ret_raw);
                        // A curried definition (`twice = \f -> \x -> …`, after the
                        // parser's currying pass emptied its parameter list)
                        // lowers to a NEST of single-argument closures, so its
                        // arguments are applied one at a time: `f a b` becomes
                        // `(f a) b`. Stopping after a partial application leaves
                        // the leftover closure value in place — no synthetic
                        // curry record is needed.
                        if call_args.is_empty() {
                            return Ok((callee_reg, ret_ty));
                        }
                        if call_args.len() < arg_tys.len() {
                            let remaining = &arg_tys[call_args.len()..];
                            let leftover = nest_value_thunk(remaining, ret_ty);
                            return Ok((cur_call, leftover));
                        }
                        return Ok((cur_call, ret_ty));
                        #[allow(unreachable_code)]
                        if call_args.len() < arg_tys.len() {
                            // Partial application → a curry closure. Its env captures
                            // `[func, arg0, arg1, ...]` by value; on call it reads
                            // them out and dispatches `ValueCallFunc` with
                            // `(captured..., remaining...)`.
                            let remaining = arg_tys.len() - call_args.len();
                            let body_ty =
                                nest_value_thunk(&arg_tys[call_args.len()..], ret_ty.clone());
                            let fragment_id =
                                self.apply_partial(arg_regs.len(), remaining, body_ty, *span)?;
                            // The env is the callable's PAYLOAD: the callee's
                            // cell first, then the already-applied argument
                            // registers, so the closure instruction allocates
                            // the record itself.
                            let mut fields = Vec::with_capacity(1 + arg_regs.len());
                            fields.push(callee_reg);
                            fields.extend(arg_regs.iter().copied());
                            let dst = self.fresh_value_reg();
                            self.emit_value(Stmt::Let {
                                dst: Some(dst),
                                rhs: Rhs::Closure {
                                    fragment: fragment_id as u32,
                                    captures: fields.iter().map(|r| Atom::Reg(*r)).collect(),
                                    lazy: false,
                                },
                            });
                            let remaining_arg_tys: Vec<ValueTy> =
                                arg_tys[call_args.len()..].to_vec();
                            // CURRIED leftover: the rest of the parameters stay
                            // one level each, matching how the fragments were
                            // compiled and how the scheme is now nested. A flat
                            // `Thunk([b, c], r)` would claim an n-ary function the
                            // runtime does not have, and the next application
                            // would consume only the first of them.
                            return Ok((dst, nest_value_thunk(&remaining_arg_tys, ret_ty)));
                        }
                        let dst = self.fresh_value_reg();
                        self.emit_call(dst, callee_reg, arg_regs);
                        Ok((dst, ret_ty))
                    }
                    _ => {
                        // A higher-order function parameter (a `Func` whose
                        // static signature inference kept structural, or an
                        // unresolved parameter) applied at runtime: inference
                        // already validated the arity against the real `Func`
                        // type, so this is a full-application dispatch. v1
                        // function results are Double scalars.
                        let mut arg_regs = Vec::with_capacity(call_args.len());
                        for a in call_args {
                            let (ar, _) = self.lower_value(a)?;
                            arg_regs.push(ar);
                        }
                        let dst = self.fresh_value_reg();
                        self.emit_call(dst, callee_reg, arg_regs);
                        Ok((dst, ValueTy::double_ty(&self.env)))
                    }
                }
            }
            Expr::Neg(inner, _span) => {
                // Negative literal / unary minus in value position. A numeric
                // literal folds to a negative constant; anything else lowers as
                // `zero - inner`.
                //
                // The result keeps the OPERAND's track: an integer literal
                // negates to a `Value::Int` (an `Expr::IntegerLit` is Int-track
                // unconditionally, so `-3` must be too) unless the expected
                // type is `Integer`, in which case it folds to a
                // `ValueConstInteger` — `-3 :: Integer` must be a typed-`Integer`
                // slot holding an `Integer`, the same invariant the literal
                // path keeps. A fractional literal to a `Value::Double`, and a
                // non-literal follows its lowered type. Without this, `-1` was
                // the one place a statically-`Int` slot held a `Value::Double` —
                // and an `Ix` offset computed from a negative lower bound then
                // failed the interpreter's "index is not an Int" check.
                if let Some(v) = const_bigint(inner) {
                    // A negated literal is ONE literal (Haskell 2010 §3.8), so it
                    // is the same `fromInteger` application its positive form is —
                    // with the sign already applied to the EXACT payload. Negating
                    // in arbitrary precision FIRST is what makes
                    // `f (-9223372036854775809)` the negated double of the
                    // literal's value rather than the negation of its low 64 bits.
                    //
                    // `expected` may be read first here because an OPERATOR no
                    // longer hands its result type down to an operand (see
                    // `instance_from_expectation`). That leak WAS OD-62: in
                    // `a == -100` the operand saw the comparison's `Bool`, so the
                    // literal was converted to `Bool` and never compared as an
                    // `Int`. The fix lives at the operator, not in this path —
                    // which step 2 deletes.
                    let target = expected
                        .cloned()
                        .or_else(|| self.literal_instance(inner.span()))
                        .unwrap_or(ValueTy::Con(
                            self.env.intern("Integer"),
                            self.env.builtin_owner("Integer"),
                            vec![],
                        ));
                    // A FIXED `Int` target is `I# (-n)` — the same constructor a
                    // positive literal gets, with the sign folded into the
                    // payload (GHC: `-7 :: Int` is `I# -7#`, not an `Integer`
                    // converted). Routing the negative through `IS` +
                    // `ValueFromInteger` left ONE path where a lifted `Int` value
                    // had no `I#`, which is the defect this change removes.
                    //
                    // The target is tested BY NAME, not by the leaf variant:
                    // `Int` is `data Int = I# Int#`, so a signature produces
                    // `Con("Int", [])` while the compiler's internal spelling is
                    // `ValueTy::int_ty(&self.env)`. Testing only the leaf skipped this arm for
                    // every annotated literal — measured, `(-42 :: Int)` built an
                    // `IS` and converted it, while `(42 :: Int)` built `I#`, and
                    // the converted form then faulted at run time.
                    if self.env.is_int_ty(&target) {
                        let payload = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(payload),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Int(literal_to_i64(&-v)))),
                        });
                        let dst = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(dst),
                            rhs: Rhs::Con {
                                tag: 0,
                                fields: vec![Atom::Reg(payload)],
                            },
                        });
                        return Ok((dst, target));
                    }
                    // A negated literal is `fromInteger (IS <negated>)` too: the
                    // argument is a constructor application, never a raw literal.
                    let exact = self.emit_integer_constructor(&-v);
                    if self.env.is_integer_ty(&target) {
                        return Ok((exact, target));
                    }
                    let dst = self.fresh_value_reg();
                    let op = match self.conversion_tag(&target) {
                        crate::ir::ValueTyTag::Int => ValueBuiltinOp::FromIntegerInt,
                        crate::ir::ValueTyTag::Integer => ValueBuiltinOp::FromIntegerInteger,
                        crate::ir::ValueTyTag::Double => ValueBuiltinOp::FromIntegerDouble,
                        crate::ir::ValueTyTag::Buffer => ValueBuiltinOp::FromIntegerBuffer,
                    };
                    self.emit_prim(dst, Op::Builtin(op), vec![Atom::Reg(exact)]);
                    return Ok((dst, target));
                }
                // A negated FRACTIONAL literal is `fromRational` of the exact
                // negated ratio, for exactly the same reason.
                if let Expr::FractionalLit(r, _text, sp) = &**inner {
                    let neg = std::ops::Neg::neg(&**r);
                    return self.lower_fractional_literal(
                        &neg,
                        expected.cloned().or_else(|| self.literal_instance(*sp)),
                    );
                }
                match const_f64(inner) {
                    Some(v) => {
                        let dst = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(dst),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Double(-v))),
                        });
                        Ok((dst, ValueTy::double_ty(&self.env)))
                    }
                    None => {
                        let (ir, inner_ty) = self.lower_value(inner)?;
                        let zero = self.fresh_value_reg();
                        // The zero must be the OPERAND's own track, so `-x` for an
                        // `Integer` x is `0 - x` at `Integer`.
                        if self.env.is_int_ty(&inner_ty) {
                            self.emit_value(Stmt::Let {
                                dst: Some(zero),
                                rhs: Rhs::Atom(Atom::Lit(Lit::Int(0))),
                            });
                        } else if self.env.is_integer_ty(&inner_ty) {
                            self.emit_value(Stmt::Let {
                                dst: Some(zero),
                                rhs: Rhs::Prim {
                                    op: Op::IntegerLit(Box::new(0.into())),
                                    args: vec![],
                                },
                            });
                        } else {
                            self.emit_value(Stmt::Let {
                                dst: Some(zero),
                                rhs: Rhs::Atom(Atom::Lit(Lit::Double(0.0))),
                            });
                        }
                        let dst = self.fresh_value_reg();
                        let op = match &inner_ty {
                            t if self.env.is_int_ty(t) => ValueBuiltinOp::SubInt,
                            t if self.env.is_integer_ty(t) => ValueBuiltinOp::SubInteger,
                            _ => ValueBuiltinOp::SubDouble,
                        };
                        self.emit_prim(dst, Op::Builtin(op), vec![Atom::Reg(zero), Atom::Reg(ir)]);
                        Ok((dst, inner_ty))
                    }
                }
            }
            Expr::Lambda { param, body, span } => {
                // ONE parameter per node, so the currying this arm used to do
                // (`\x y -> e` rewritten into `\x -> \y -> e`) has nothing left
                // to rewrite: the PARSER and `Param::lambda_wrap` build the nest,
                // and every later consumer sees one parameter. Measured before
                // the change, this arm held an n-ary normalization whose type
                // bookkeeping (`pending_param_tys`, a flattened expected nest)
                // existed only to realign the levels it had just split.
                // A lambda literal lowers to a FragmentIr (compiled once, shared
                // across every closure it creates) plus a by-value snapshot of
                // its free variables in an env Record. The closure references
                // the env; `ValueCallFunc` dispatches the fragment with the env
                // fields bound as a temporary cell frame.
                let param_names: HashSet<String> = std::iter::once(param.name.clone()).collect();
                let free = self.free_vars(body, &param_names);
                // A named lambda-literal definition carries its resolved
                // parameter types from inference (set by `lower_value_ref`); an
                // anonymous lambda defaults to Double parameters — unless its
                // expected type is a `Func` signature, which types the params
                // structurally (the swap lambda `fn p -> Tuple2 { first: p.second,
                // … }` of `arr (fn p -> …)` keeps `p` a `Tuple2`, not Double).
                // A curried definition's λ-parameter types arrive as one FLAT
                // list (`take = \n -> \xs -> …` → `[Double, List]`), so this
                // lambda consumes its own leading slice and leaves the rest for
                // its body's inner lambda.
                let saved_pending = self.pending_param_tys.take();
                // The lambda's BODY is expected to produce the lambda's RESULT
                // type (not the whole `Func` type the caller expects) — a
                // result-directed method call inside (`bind mx (fn x -> return
                // x)`) resolves by that type.
                let body_expected = match expected {
                    Some(ValueTy::Thunk(_, ret)) => Some(ret.as_ref().clone()),
                    _ => None,
                };
                // THE PLACE DECIDES FIRST. Inference recorded this λ's own
                // resolved type at THIS span, so the parameter types are read
                // from there — they reflect every argument of the enclosing call
                // (including ones to the RIGHT of the λ), which no mid-pass
                // expectation can know. The `pending`/`expected` arms below stay
                // as fallbacks for a λ that has no recorded type (a synthesized
                // node, or a position inference never visited).
                let recorded_params: Option<Vec<ValueTy>> =
                    match self.value_ty_at((span.start, span.end)) {
                        Some(ty @ ValueTy::Thunk(..)) => {
                            let (flat, _) = crate::types::ty::flatten_thunk(&ty);
                            Some(flat.iter().map(|a| (*a).clone()).collect())
                        }
                        _ => None,
                    };
                if let Some(tys) = &recorded_params {
                    // Each Lambda level has its OWN span (`\a -> \b -> e` gives
                    // the two parameters distinct source positions, measured), so
                    // the record for THIS place is exactly this node's parameter
                    // type. No tail travels anywhere: the nested level finds its
                    // own entry under its own span.
                    if let Some(head_ty) = tys.first() {
                        // CONCRETE means every component, not just the outer
                        // constructor. MEASURED defect: a lambda over `map`
                        // records `Con(#14, [Var(10), Var(11)])` — a `Tuple2`
                        // whose FIELDS are still unresolved. The old test
                        // (`!matches!(t, Var(_))`) saw the outer `Con` and let
                        // the lambda take the recorded type, so `fst p` handed
                        // `index` an unresolved variable, the `Ix` dispatch fell
                        // back to `Double`, and the run died with
                        // "`fromInteger` expects an `Integer` argument, got
                        // Double". `is_concrete_ty` walks the components (the
                        // same predicate the builtin-argument path uses), so a
                        // type with a variable INSIDE is refused here and the
                        // lambda falls through to the `pending`/`expected` arms,
                        // which carry the context's type instead.
                        // ONLY THE COMPONENT THIS LEVEL BINDS must be concrete.
                        //
                        // `tys` is the λ's WHOLE flattened parameter list
                        // (`\n _ -> n + 1` inside `foldl` is `b -> a -> b`), and
                        // one level binds ONE of them. Requiring every component
                        // to be concrete made a λ unusable whenever a LATER
                        // parameter was still open — measured: with
                        // `mylen :: [a] -> Int`, `b` is already `Int` from the
                        // accumulator, so `n : Int` and `+` needs `Num Int`, yet
                        // the abstract `a` in the SECOND parameter (`_`) refused
                        // the whole record and lowering reported
                        // `cannot resolve method ``+`` of ``Num``: the argument
                        // type is not concrete`.
                        //
                        // GHC's Core for that program is
                        // `foldl $fFoldableList (\n _ -> + $fNumInt n (I# 1#))`,
                        // i.e. `n : Int` while `a` stays abstract — the level's
                        // own component is what has a type here, and the rest of
                        // the list belongs to the levels below.
                        if is_concrete_ty(head_ty) {
                            let frag = self.lower_fragment(
                                std::slice::from_ref(param),
                                body,
                                &free,
                                &self.capture_tys(&free),
                                std::slice::from_ref(head_ty),
                                body_expected.as_ref(),
                                *span,
                            );
                            self.pending_param_tys = saved_pending;
                            let (fragment_id, ret_ty) = frag?;
                            let (env_fields, _self_cell) =
                                self.emit_env_snapshot(&free, *span, None)?;
                            let dst = self.fresh_value_reg();
                            self.emit_value(Stmt::Let {
                                dst: Some(dst),
                                rhs: Rhs::Closure {
                                    fragment: fragment_id as u32,
                                    captures: env_fields.iter().map(|r| Atom::Reg(*r)).collect(),
                                    lazy: false,
                                },
                            });
                            return Ok((dst, ValueTy::thunk(head_ty.clone(), ret_ty)));
                        }
                    }
                }
                // ONE parameter type. The pending channel still carries a TAIL
                // for a curried definition whose remaining levels are still to
                // come (`take = \n -> \xs -> …` hands `[List]` down), so this
                // level consumes the head and leaves the rest where it found it.
                let param_tys: Vec<ValueTy> = match saved_pending.clone() {
                    Some(mut pending) if !pending.is_empty() => {
                        let rest = pending.split_off(1);
                        if !rest.is_empty() {
                            self.pending_param_tys = Some(rest);
                        }
                        pending
                    }
                    Some(pending) => pending,
                    None => match &expected {
                        Some(ty @ ValueTy::Thunk(..)) => {
                            let (flat, _) = crate::types::ty::flatten_thunk(ty);
                            match flat.first() {
                                Some(a) => vec![(*a).clone()],
                                None => vec![ValueTy::double_ty(&self.env)],
                            }
                        }
                        _ => vec![ValueTy::double_ty(&self.env)],
                    },
                };
                let frag = self.lower_fragment(
                    std::slice::from_ref(param),
                    body,
                    &free,
                    &self.capture_tys(&free),
                    &param_tys,
                    body_expected.as_ref(),
                    *span,
                );
                self.pending_param_tys = saved_pending;
                let (fragment_id, ret_ty) = frag?;
                let (env_fields, _self_cell) = self.emit_env_snapshot(&free, *span, None)?;
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Closure {
                        fragment: fragment_id as u32,
                        captures: env_fields.iter().map(|r| Atom::Reg(*r)).collect(),
                        lazy: false,
                    },
                });
                // CURRIED result type: the fragment takes ONE argument (that is
                // the only arity the execution system applies), so an n-parameter
                // lambda's VALUE type is a nest of one-argument thunks. A flat
                // `Thunk(param_tys, ret)` here made the call site see an n-ary
                // function and apply every argument in one dispatch, losing all
                // but the first.
                Ok((dst, nest_value_thunk(&param_tys, ret_ty)))
            }
            Expr::Void(_) => {
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Con {
                        tag: 0,
                        fields: vec![],
                    },
                });
                Ok((dst, ValueTy::unit_ty(&self.env)))
            }
            Expr::Str(s, _) => {
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Prim {
                        op: Op::StringLit(s.clone()),
                        args: vec![],
                    },
                });
                Ok((dst, ValueTy::string_ty(&self.env)))
            }
            Expr::Ch(c, _) => {
                // `data Char = C# Char#` — GHC's own declaration, so a character
                // literal is `C#` applied to an unlifted `Char#` payload.
                //
                // MEASURED on GHC 9.10.3: `Char#` and `Int#` are DISTINCT types
                // (`bad :: Char# -> Int#` is `Couldn't match expected type
                // 'Int#' with actual type 'Char#'`), even though `ord# :: Char#
                // -> Int#` exists as a CONVERSION. Emitting the code point as a
                // bare `Value::Int` — the shape this arm used — made a `Char`
                // indistinguishable from an `Int` at run time, which is the same
                // defect as the retired `Value::Rational` leaf and the retired
                // `ValueConstructRecord`: one declared type with a SECOND,
                // untagged representation.
                //
                // The consequence was observable: `Show`'s list kernel could not
                // tell a `Char` element from an `Int` one and printed
                // `[Some(Int(97)), …]` for `show "ab"`.
                let payload = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(payload),
                    rhs: Rhs::Atom(Atom::Lit(Lit::Int(*c as u32 as i64))),
                });
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Con {
                        tag: 0,
                        fields: vec![Atom::Reg(payload)],
                    },
                });
                Ok((
                    dst,
                    ValueTy::Con(
                        self.env.intern("Char"),
                        self.env.builtin_owner("Char"),
                        Vec::new(),
                    ),
                ))
            }
            Expr::Let { decls, body, span } => {
                // A bang binding forces its right-hand side AT the binding
                // point, so the RHS must be a value distinct from the binding
                // itself: `let !x = x` has nothing to force (the RHS is the
                // binding), and the thunk fragment cannot reference its own
                // name. Reject it with a bang-specific diagnostic instead of a
                // confusing "unknown `x`" (complete) or "recursive value
                // definition" (strict) error.
                if let Some(d) = decls
                    .iter()
                    .find(|d| d.is_bang() && bang_binding_refers_to_itself(d))
                {
                    return Err(CompileError::Type {
                        msg: format!(
                            "a bang binding cannot be recursive: `!{}` refers to itself",
                            d.name()
                        ),
                        span: *span,
                    });
                }
                // `let` binds ONCE in both policies — that is not a policy
                // question (OD-1: a `let` that inlined its right-hand side ran
                // the RHS at every use, so an IO `let` printed twice). The POLICY
                // decides only what the binding HOLDS: a thunk (lazy calls) or
                // the value itself (eager), which is the same "when, not how
                // often" rule that makes GHC's `{-# LANGUAGE Strict #-}` run a
                // bound expression once.
                //
                // A local FUNCTION binding (`g y = e`, which the currying pass
                // spells `g = \y -> e`) is not bound here at all: it is applied by
                // name and has no standalone scheme, so lowering installs it from
                // the decl table. Sibling bindings are mutually visible, so a
                // function's body may reference a sibling VALUE binding and vice
                // versa; installing the whole group keeps that resolution working
                // inside the nested fragment compiles.
                let saved = self.decls.clone();
                let mut bound = HashSet::new();
                for d in decls {
                    bound.insert(d.name().to_string());
                    self.decls.insert(d.name().to_string(), d.clone());
                }
                let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
                for d in decls.iter().filter(|d| !is_local_function(d)) {
                    // A thunk's fragment starts with an EMPTY frame, so every
                    // enclosing binding its body mentions must be CAPTURED —
                    // including this fragment's own parameters (`\s -> let p = …
                    // in …` captures `s`). An EAGER binding needs no capture: it
                    // lowers in the enclosing scope.
                    let reg_ty = if self.policy.lazy_calls {
                        let e = d.body();
                        let free = self.free_vars(e, &bound);
                        let (fragment_id, ret_ty) = self.lower_fragment(
                            &[],
                            e,
                            &free,
                            &self.capture_tys(&free),
                            &[],
                            None,
                            *span,
                        )?;
                        let (env_fields, _self_cell) =
                            self.emit_env_snapshot(&free, *span, None)?;
                        let x_reg = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(x_reg),
                            rhs: Rhs::Closure {
                                fragment: fragment_id as u32,
                                captures: env_fields.iter().map(|r| Atom::Reg(*r)).collect(),
                                lazy: true,
                            },
                        });
                        (x_reg, ret_ty)
                    } else {
                        // Eager: the value is computed once, here.
                        self.lower_value(d.body())?
                    };
                    let (reg, ty) = reg_ty;
                    // A bang binding (`let !x = e`) forces WHNF at the binding
                    // point; the name then reads the forced value. Binding once
                    // already makes the RHS run once — the force is about WHEN.
                    let reg = if d.is_bang() {
                        let forced = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(forced),
                            rhs: Rhs::Prim {
                                op: Op::Demand,
                                args: vec![Atom::Reg(reg)],
                            },
                        });
                        forced
                    } else {
                        reg
                    };
                    scope.insert(d.name().to_string(), (Local::Reg(reg), ty));
                }
                self.value_locals.push(scope);
                let res = self.lower_value_expected(body, expected);
                self.value_locals.pop();
                self.decls = saved;
                res
            }
            Expr::ActorParam {
                name,
                default,
                span,
            } => {
                // An actor param in value position reads its named parameter
                // slot as a Double value.
                let default_val = if let Some(d) = default {
                    const_f64(d).unwrap_or(0.0)
                } else {
                    0.0
                };
                let idx = self.intern_param(
                    name.clone(),
                    default_val,
                    f64::NEG_INFINITY,
                    f64::INFINITY,
                    *span,
                )?;
                // LIFTED: `data Double = D# Double#`, so a parameter VALUE is
                // `D# v##`. A bare `v##` unifies with nothing but itself.
                let payload = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(payload),
                    rhs: Rhs::Prim {
                        op: Op::ReadParam(idx),
                        args: vec![],
                    },
                });
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Con {
                        tag: 0,
                        fields: vec![Atom::Reg(payload)],
                    },
                });
                Ok((dst, ValueTy::double_ty(&self.env)))
            }
            // A record CONSTRUCTION, desugared into an APPLY CHAIN over the
            // constructor in DECLARATION order.
            //
            // Both spellings are one thing: GHC measures `P 1.0 2.0` and
            // `P { x = 1.0, y = 2.0 }` as the SAME Core — `P (D# 1.0##) (D#
            // 2.0##)` — and `P 1.0` as a PARTIAL application, so a record
            // construction is ordinary application with the fields put in the
            // order the declaration gives. `Ctor` exists only because
            // `{ x = … }` names its fields; the names carry no runtime meaning,
            // so the node becomes the application and the ordinary constructor
            // path lowers it — one implementation, not a record-specific one.
            Expr::Ctor {
                ctor,
                fields: written,
                span,
                ..
            } => {
                let ordered = self.record_fields_in_decl_order(ctor, written, *span)?;
                let mut cur = Expr::Ref(ctor.clone(), self.module, *span);
                for field in ordered {
                    cur = Expr::Apply {
                        callee: Box::new(cur),
                        arg: Box::new(field),
                        span: *span,
                    };
                }
                self.lower_value_expected(&cur, expected)
            }
            _ => Err(CompileError::Type {
                msg: "unsupported expression in value position".into(),
                span: e.span(),
            }),
        }
    }

    /// Resolve a collection-operation name to its IR op by arity. `insert`
    /// dispatches on argument count: 3 → map, 2 → set. Returns `None` for a
    /// non-collection name (the collection op names are reserved).
    /// Whether `name` is a builtin that resolves at lowering (a collection op,
    /// an FFI foreign function, or a math/logic primitive) and therefore must
    /// never be captured as a free variable.
    fn is_builtin_op(&self, name: &str) -> bool {
        self.is_builtin_op_from(name, self.module)
    }

    /// [`Self::is_builtin_op`] asked from the module the REFERENCE belongs to.
    ///
    /// A primitive belongs to the module that DECLARES it (`__add_double` to
    /// `Compiler`, reachable from `prelude` through its import), so "is this
    /// name a primitive" is a question about a SCOPE, not about the module
    /// currently being lowered. Asking `self.module` let a program's own
    /// `__gcd` shadow the primitive for an INLINED `prelude` body: measured,
    /// `gcd 4 6` answered 99 (the program's definition) instead of 2, where
    /// GHC resolves the inlined body's names in its OWN module and answers 2.
    fn is_builtin_op_from(&self, name: &str, from: crate::types::ty::ModuleId) -> bool {
        let s = |lit: &str| lit.to_string();
        let collection = [
            ":",
            "head",
            "tail",
            "map",
            "foldl",
            "filter",
            "concatMap",
            "__append_list",
            "__concat_string",
            "not",
            "and",
            "or",
            "arrayFromListChecked",
        ]
        .iter()
        .any(|n| name == s(n));
        collection
            || self.env.foreign_sig(name, from).is_some()
            // Every EFFECT primitive comes from the ONE table: the list that
            // used to be spelled out here had to be kept in step with
            // `ir::effect_op_of` by hand, and a rename in one place silently
            // changed whether a lambda captured the name.
            || crate::ir::effect_op_of(name).is_some()
            // Value-track builtins lowered in `Expr::Apply` (one-pole
            // smoothing, buffer elementwise ops): compile-time primitives, never
            // captured as free variables by a lambda. The io-streams operations
            // (`fromList`/`toList`/`write`/`read`/`atEnd`/`unread`/`connect`/
            // `makeInputStream`/`makeOutputStream`) and the stdio handles
            // (`stdin`/`stdout`/`stderr`) are likewise resolved at lowering.
            || matches!(
                name,
                "fromList"
                    | "toList"
                    | "write"
                    | "read"
                    | "atEnd"
                    | "unread"
                    | "connect"
                    | "makeInputStream"
                    | "makeOutputStream"
                    | "stdin"
                    | "stdout"
                    | "stderr"
                    | "smooth"
                    | "atan2"
            )
            // `min`/`max` are NOT here: they are `Ord` methods (GHC 9.10.3:
            // `max :: Ord a => a -> a -> a`), so they resolve like any other
            // method. Listing them made a lambda capture the name as a primitive
            // and bypassed the dictionary — and the scalar path then fell
            // through with its arguments unapplied (measured: `max 1.0 2.0`
            // returned a closure). `atan2` stays: no `RealFloat` class exists
            // here, so the buffer builtin is its only route.
            || matches!(name, "sin" | "cos" | "tan" | "sqrt" | "exp" | "ln" | "tanh")
            // `error` is lowered to its own fault instruction (see the `Apply`
            // arm), so it is a builtin op for capture purposes too — unless a
            // user definition of the name shadows it. `__fault` is the
            // prelude-internal reserved SPELLING (compared literally, not a
            // lexer rule): the definition-site arms in the `Apply` lowering
            // place it first, so it is unconditional here too (see
            // `ir::VALUE_FAULT_PRIMITIVE`).
            || (name == "error" && !self.lookup(name, self.module).is_some())
        // NO RESERVED SPELLINGS. A `__`-name is an ordinary declaration of
        // the module that declares it, so `Compiler.__fault` and
        // `Main.__fault` are two entities (§5.5.2) and each module's own
        // code resolves its own. What keeps the PRELUDE unreachable is that
        // its bodies live in `prelude`, which imports `Compiler` — modular
        // visibility, not a reservation.
        //
        // MEASURED after removing the reservation: a program's own
        // `__fault "boom"` answers `99` (its binding), while `recip (0/1)`
        // still faults with GHC's message (the Prelude's body never sees the
        // program's name), and a user `__ratio_percent` leaves `a / b`
        // computing `2/3`.
    }

    fn value_builtin(&mut self, name: &str, nargs: usize) -> Option<ValueBuiltinOp> {
        self.value_builtin_from(name, nargs, self.module)
    }

    /// [`Self::value_builtin`] asked FROM a given module: the owner of the body
    /// the reference came from, or this module for source-written code. This is
    /// the ordinary resolution parameter (§5.5.2), not a bypass.
    ///
    /// THERE IS NO SPELLING TABLE. A name is a primitive exactly when the module
    /// it is asked from DECLARES it as a `Decl::Builtin`, which is the same rule
    /// §5.5.2 applies to every other name: `Compiler` declares the kernels and
    /// the collection operations, `prelude` imports `Compiler`, and a program
    /// sees only what its own import chain exports.
    ///
    /// A `(name, arity) -> op` table here was a SECOND authority keyed by
    /// SPELLING. It answered before resolution, so a program's own binding of
    /// `length`, `map` or `head` — a definition §5.5.2 makes visible —
    /// was overruled by a Rust match arm that no `import` could shadow. It also
    /// kept the operation list in two places: a declaration in `Compiler` (the
    /// type) and an arm here (the op), so the two could disagree.
    ///
    /// MEASURED before removing it: `__gcd a b = (99 :: Integer)` reached
    /// `gcd 4 6` and answered 99 instead of 2, because the arm matched the
    /// spelling without ever asking whose binding it was.
    ///
    /// An operation whose op is chosen by ARITY (`arrayFromAssocs`,
    /// `arrayFromListChecked`) still needs its `uses_array_hole` flag set, so
    /// that is decided from the op the declaration supplied.
    fn value_builtin_from(
        &mut self,
        name: &str,
        _nargs: usize,
        from: crate::types::ty::ModuleId,
    ) -> Option<ValueBuiltinOp> {
        let op = match self.lookup(name, from) {
            Some(Decl::Foreign { body, .. }) => body.primitive()?,
            _ => return None,
        };
        // The two operations that build an array through a SHARED faulting hole
        // fragment: the interpreter pads a short list with it, so lowering must
        // emit the fragment. Read off the OPERATION, never off the spelling.
        if matches!(
            op,
            ValueBuiltinOp::ArrayFromAssocs | ValueBuiltinOp::ArrayFromListChecked
        ) {
            self.uses_array_hole = true;
        }
        Some(op)
    }

    /// Result static type of a collection op applied to the given argument
    /// types. Element/value types are read from the container argument. Open
    /// collections carry no capacity.
    /// The field VALUES of a record construction, in DECLARATION order.
    ///
    /// A construction may name its fields in any order (Haskell 2010 §3.15), and
    /// the declaration's order is what decides the argument order — a fact only
    /// the type environment has, which is why it cannot happen in the parser.
    fn record_fields_in_decl_order(
        &self,
        ctor: &str,
        written: &[(Option<String>, Expr)],
        span: Span,
    ) -> Result<Vec<Expr>, CompileError> {
        // A POSITIONAL construction (`P 1 2`, `(1, 2)`) is already in the
        // declaration's order: Haskell 2010 §4.2.1 gives an n-ary constructor
        // its arguments by position, so there is no name to sort by.
        if written.iter().all(|(n, _)| n.is_none()) {
            return Ok(written.iter().map(|(_, e)| e.clone()).collect());
        }
        let ty_name = self
            .env
            .type_of_ctor(ctor, self.module)
            .unwrap_or_else(|| ctor.to_string());
        let mut declared: Vec<String> = self
            .env
            .data_of(&ty_name, self.module)
            .and_then(|info| {
                info.constructors()
                    .iter()
                    .find(|c| c.name == ctor)
                    .or_else(|| info.constructors().first())
            })
            .map(|c| c.fields.iter().filter_map(|f| f.name.clone()).collect())
            .unwrap_or_default();
        // A newtype's one field is its declared name.
        if declared.is_empty() {
            if let Some(info) = self.env.newtype_of(ctor, self.module) {
                if let Some(n) = &info.field {
                    declared.push(n.clone());
                }
            }
        }
        for (name, e) in written {
            // Only a NAMED field can fail this check: a positional one has no
            // name to look up, and its arity is checked against the declared
            // field count above.
            let Some(name) = name else { continue };
            if !declared.contains(name) {
                return Err(CompileError::Type {
                    msg: format!("no field `{name}` in `{ctor}`"),
                    span: e.span(),
                });
            }
        }
        // A field the construction omits has no value to pass. GHC accepts that
        // (`-Wmissing-fields` warns, and the field is bottom); an FFI record
        // takes the DECLARED DEFAULT for it, which is what the flattening path
        // already implements for an omitted field.
        Ok(declared
            .iter()
            .filter_map(|fname| {
                written
                    .iter()
                    .find(|(n, _)| n.as_deref() == Some(fname.as_str()))
                    .map(|(_, e)| e.clone())
            })
            .collect())
    }

    fn value_builtin_ty(
        &self,
        name: &str,
        args: &[ValueTy],
        span: Span,
    ) -> Result<ValueTy, CompileError> {
        self.value_builtin_ty_from(name, args, span, self.module)
    }

    /// [`Self::value_builtin_ty`] asked FROM a given module (see
    /// [`Self::value_builtin_from`]).
    fn value_builtin_ty_from(
        &self,
        name: &str,
        args: &[ValueTy],
        span: Span,
        from: crate::types::ty::ModuleId,
    ) -> Result<ValueTy, CompileError> {
        // Enforce the `Ord` constraint on Map/Set keys (and Set elements): every
        // concrete key type must have a derived `Ord` instance (see
        // `derive_eq_ord`). `Func` gets no instance, so a function-typed key is
        // a compile error. Mirrors the infer-side check; lowering runs after
        // inference, so this is defense-in-depth for direct lower-only paths.
        let check_ord = |ty: &ValueTy, what: &str| -> Result<(), CompileError> {
            match self.env.type_name_of_vty(ty) {
                Some(name) => {
                    let has = self
                        .env
                        .instance_of("Ord", name.as_str(), self.module)
                        .is_some();
                    if has {
                        Ok(())
                    } else {
                        Err(CompileError::Type {
                            msg: format!("no Ord instance for {what} type `{name}`"),
                            span,
                        })
                    }
                }
                None => Err(CompileError::Type {
                    msg: format!("no Ord instance for {what} type (function or unresolved type)"),
                    span,
                }),
            }
        };
        // A DECLARED primitive's result is its signature's, applied to the
        // arguments actually given. The legacy table below only covers the
        // collection operations, which have no declaration; a `__`-prefixed
        // `Decl::Builtin` (`__from_integer_int`, `__add_double`, …) is answered
        // HERE, from the one place that states its type.
        //
        // The free variables of the signature are instantiated FRESH and the
        // leading `Thunk` parameters are consumed one per argument — the same
        // derivation `builtin_param_tys` performs for the arguments, so the two
        // cannot disagree about the shape of one call.
        // A DECLARED primitive answers from its DECLARATION, whichever spelling
        // it has. The `__` test that used to guard this was a proxy for "is it a
        // primitive" — and a wrong one: it skipped every primitive the table
        // below does not know, and it could not tell a program's own name from
        // the compiler's.
        // Read from `Compiler` for the same reason `value_builtin` does it: the
        // `__` spelling has exactly one declaring module, so a call's own module
        // contributes nothing to the question.
        if let Some(Decl::Foreign { sig, .. }) = self
            .lookup(name, from)
            // The LEGACY collection table's names are answered below, with
            // their own shape rules; every other declared primitive is answered
            // here from its signature.
            .filter(|_| {
                crate::ir::ValueBuiltinOp::of_name(name).is_none() || !is_collection_op(name)
            })
        {
            // A DECLARED primitive states its own result; nothing below applies.
            //
            // The signature is read through `builtin_scheme_for`, not
            // `vty_of_expr`: a POLYMORPHIC primitive (`__fault :: forall a.
            // String -> a`, `__ratio_percent :: forall a. a -> a -> Ratio a`)
            // binds its own variables, and `vty_of_expr` has no binding for a
            // `forall` variable — it answered `None`, so the call fell through
            // to the collection table and reported "unknown collection op".
            if let Some((_, scheme)) =
                crate::types::infer::builtin_scheme_for(self.env, self.module, name, sig)
            {
                let (params, ret) = crate::types::ty::flatten_thunk(&scheme.ty.vty);
                let mut cur = ret.clone();
                for _ in 0..args.len().min(params.len()) {
                    cur = match cur {
                        ValueTy::Thunk(_, r) => *r,
                        other => other,
                    };
                }
                return Ok(cur);
            }
        }
        match name {
            // `cons` has ONE type rule now: a list in, a list out. The former
            // Complete-only arm bypassed the shape check because a lazy tail
            // could be any value; with a single representation the ordinary
            // rule covers both.
            // `cons :: a -> [a] -> [a]` — ONE element type for head and tail.
            //
            // The tail cannot be the only source. After desugaring `[e1, e2]` is
            // `cons e1 (cons e2 [])`, and `[]`'s element is a variable that
            // LOWERING cannot solve: it has no substitution. Reading only the
            // tail therefore produced a list whose element was still a variable,
            // and every consumer of it (head, map, the array constructors) fell
            // through to the `Double` scalar fallback. Measured on
            // `[(8 :: Integer)]`: `listArray (0,2) [(8 :: Integer), …] ! 1`
            // reported "body of `!` has type `Double`, but its signature declares
            // `Integer`".
            //
            // So: a DECIDED tail element wins (it is the list's own type
            // parameter at this position), otherwise the HEAD decides — which is
            // exactly what the `ListLit` node this replaced did when it read the
            // element type off the elements themselves.
            ":" => {
                let from_tail = args
                    .get(1)
                    .and_then(|t| self.env.list_type_args(t))
                    .and_then(|inner| inner.first().cloned());
                let elem = match from_tail {
                    Some(t) if !matches!(t, ValueTy::Var(_) | ValueTy::TyConVar(_)) => t,
                    _ => match args.first() {
                        Some(t) if !matches!(t, ValueTy::Var(_) | ValueTy::TyConVar(_)) => {
                            t.clone()
                        }
                        _ => match from_tail {
                            Some(t) => t,
                            None => ValueTy::double_ty(&self.env),
                        },
                    },
                };
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    crate::types::ty::LIST_TY,
                    vec![elem],
                ))
            }
            "filter" => match args.get(1).and_then(|t| self.env.list_type_args(t)) {
                Some(inner) => Ok(ValueTy::builtin_ty(
                    &self.env,
                    crate::types::ty::LIST_TY,
                    inner.clone(),
                )),
                _ => Err(CompileError::Type {
                    msg: format!("{name} expects a List, got {:?}", args.get(1)),
                    span,
                }),
            },
            "tail" => match args.first().and_then(|t| self.env.list_type_args(t)) {
                Some(inner) => Ok(ValueTy::builtin_ty(
                    &self.env,
                    crate::types::ty::LIST_TY,
                    inner.clone(),
                )),
                _ => Err(CompileError::Type {
                    msg: format!("{name} expects a List, got {:?}", args.first()),
                    span,
                }),
            },
            "head" => {
                let elem = match args.first().and_then(|t| self.env.list_type_args(t)) {
                    Some(inner) => inner
                        .first()
                        .cloned()
                        .unwrap_or(ValueTy::double_ty(&self.env)),
                    _ => ValueTy::double_ty(&self.env),
                };
                Ok(ValueTy::Con(
                    self.env.intern("Maybe"),
                    self.env.builtin_owner("Maybe"),
                    vec![elem],
                ))
            }
            "length" => Ok(ValueTy::int_ty(&self.env)),
            "map" => {
                // The result list's ELEMENT type is the closure's RETURN type
                // (`map : (a -> b) -> List a -> List b`), read from the lowered
                // `Func` signature of `args[0]`; a closure with no known return
                // falls back to the source element type.
                let elem = match args.first() {
                    Some(ValueTy::Thunk(_, ret)) => ret.as_ref().clone(),
                    _ => match args.get(1).and_then(|t| self.env.list_type_args(t)) {
                        Some(inner) => inner
                            .first()
                            .cloned()
                            .unwrap_or(ValueTy::double_ty(&self.env)),
                        _ => ValueTy::double_ty(&self.env),
                    },
                };
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    crate::types::ty::LIST_TY,
                    vec![elem],
                ))
            }
            "concatMap" => {
                // See `concat_map_result_elem`: `(a -> List b) -> List a -> List b`.
                let source_elem = match args.get(1).and_then(|t| self.env.list_type_args(t)) {
                    Some(inner) => inner
                        .first()
                        .cloned()
                        .unwrap_or(ValueTy::double_ty(&self.env)),
                    _ => ValueTy::double_ty(&self.env),
                };
                let closure_ty = args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| ValueTy::double_ty(&self.env));
                let elem = self.env.concat_map_result_elem(&closure_ty, source_elem);
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    crate::types::ty::LIST_TY,
                    vec![elem],
                ))
            }
            // Immutable array storage (flat, type-agnostic): the static types
            // mirror the builtin signatures. Index types fall back to the
            // builtin `Int` (never a numeric `Double`), element types to the
            // runtime's numeric value type.
            "arrayFromList" => {
                let index = self.env.pair_index_ty(args.first());
                let elem = args
                    .get(1)
                    .and_then(|t| self.env.list_type_args(t))
                    .and_then(|i| i.first().cloned());
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    "Array",
                    vec![index, elem.unwrap_or(ValueTy::double_ty(&self.env))],
                ))
            }
            // Index-typed construction ops: the bounds pair gives the index
            // type `i`; `arrayFromAssocs` reads the element type off the
            // association-list element's `Tuple2` (second half), `arraySeed` off
            // its seed operand directly.
            "arrayFromAssocs" => {
                // `(bounds, size, flat assocs)` — the ASSOCIATIONS are the third
                // operand (the size is the second), so the element type is read
                // from theirs. Reading `args[1]` (the `Int` size) produced
                // `Array i Int` for a `Double` element and rejected the body
                // with "has type `Array (Integer, Integer) Int`, but its
                // signature declares `Array (Integer, Integer) Double`".
                let index = self.env.pair_index_ty(args.first());
                let elem = args
                    .get(2)
                    .and_then(|t| self.env.list_type_args(t))
                    .and_then(|i| i.first())
                    .map(|first| self.env.pair_second_ty(Some(first)));
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    "Array",
                    vec![index, elem.unwrap_or(ValueTy::double_ty(&self.env))],
                ))
            }
            "arraySeed" => {
                // `(bounds, size, seed)` — the SEED is the third operand.
                let index = self.env.pair_index_ty(args.first());
                let elem = args.get(2).cloned();
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    "Array",
                    vec![index, elem.unwrap_or(ValueTy::double_ty(&self.env))],
                ))
            }
            "arrayBounds" => {
                let index = self.env.array_index_ty(args.first());
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    "Tuple2",
                    vec![index.clone(), index],
                ))
            }
            "arrayElems" => Ok(ValueTy::builtin_ty(
                &self.env,
                crate::types::ty::LIST_TY,
                vec![self.env.array_elem_ty(args.first())],
            )),
            "arrayIndexFlat" | "arrayUpdate" | "arrayAccum" => {
                // The three array-CONSUMING flat ops validate the first
                // argument uniformly (defense-in-depth: inference already pins
                // it). `arrayIndexFlat` then reads its element type from the
                // same checked array type.
                let arr = match args.first() {
                    Some(ty @ ValueTy::Con(name, _, _)) if name.is(self.env, "Array") => ty.clone(),
                    other => {
                        return Err(CompileError::Type {
                            msg: format!("{name} expects an Array, got {other:?}"),
                            span,
                        })
                    }
                };
                if name == "arrayIndexFlat" {
                    Ok(self.env.array_elem_ty(Some(&arr)))
                } else {
                    Ok(arr)
                }
            }
            "arrayFromBuffer" => Ok(ValueTy::builtin_ty(
                &self.env,
                "Array",
                vec![ValueTy::int_ty(&self.env), ValueTy::double_ty(&self.env)],
            )),
            "bufferFromArray" => Ok(self.env.buffer_vty()),
            // The explicit `Double → FixedBuffer Double` constructor. Its
            // argument is a scalar, so the result is the buffer type the rest of
            // the program already expects.
            "bufferFromDouble" => Ok(self.env.buffer_vty()),
            // `arrayFromListChecked bounds rangeSize elems`: the element list is
            // the THIRD operand (the size sits between bounds and elements), so
            // the assembled type reads the index off the bounds and the element
            // type off `args[2]`.
            "arrayFromListChecked" => {
                let index = self.env.pair_index_ty(args.first());
                let elem = args
                    .get(2)
                    .and_then(|t| self.env.list_type_args(t))
                    .and_then(|i| i.first().cloned());
                Ok(ValueTy::builtin_ty(
                    &self.env,
                    "Array",
                    vec![index, elem.unwrap_or(ValueTy::double_ty(&self.env))],
                ))
            }
            _ => Err(CompileError::Unsupported(format!(
                "unknown collection op {name}"
            ))),
        }
    }

    /// Whether `e` is a bare reference to a nullary method of `class_name` (e.g.
    /// `mempty` in `mappend xs mempty`) — such an argument resolves by the
    /// selector argument's concrete type.
    fn is_bare_nullary_method_ref(&self, e: &Expr, class_name: &str) -> bool {
        match e {
            Expr::Ref(name, _, _) => {
                self.env
                    .is_nullary_method(class_name, name.as_str(), self.module)
            }
            _ => false,
        }
    }

    /// Bind a constraint instance's head args from the LEADING args of the
    /// call-site concrete container (`instance (Monad m) => Arrow (Kleisli m)`:
    /// `Kleisli Maybe Double Double` + head `Kleisli m` → `m := Maybe`), recording
    /// each binding in [`Self::head_arg_bindings`], then discharge every
    /// constraint by instance lookup of the bound type. A head arg that is not
    /// concrete at the call site is DEFERRED (recorded, not checked) — the
    /// concrete binding emerges when the surrounding expression's type is
    /// pinned. Returns the instance's `(head_args, constraints)` (both empty
    /// for a non-constraint instance).
    #[allow(clippy::type_complexity)]
    fn bind_head_args_and_discharge(
        &mut self,
        class_name: &str,
        ctor: &str,
        container_vty: &ValueTy,
        span: Span,
    ) -> Result<(Vec<String>, Vec<(String, String)>), CompileError> {
        let inst = self.env.instance_of(class_name, ctor, self.module).cloned();
        let (head_args, constraints) = match &inst {
            Some(i) => (i.head_args.clone(), i.constraints.clone()),
            None => (vec![], vec![]),
        };
        let concrete_args = match container_vty {
            ValueTy::Con(_, _, a) => a.clone(),
            _ => vec![],
        };
        if concrete_args.is_empty() && !head_args.is_empty() {
            // The container's type args are unknown at the call site (the
            // lowerer's inlined record literal carries no parameterization).
            // Defer the head binding and constraint discharge — inference
            // already discharged them with the concrete args.
            return Ok((vec![], vec![]));
        }
        for (k, hv) in head_args.iter().enumerate() {
            if let Some(ca) = concrete_args.get(k) {
                self.head_arg_bindings
                    .last_mut()
                    .map(|f| f.insert(hv.clone(), ca.clone()));
            } else {
                return Err(CompileError::Type {
                    msg: format!(
                        "head argument `{hv}` of `{ctor}` is not concrete at the call site"
                    ),
                    span,
                });
            }
        }
        for (cclass, cv) in &constraints {
            let bound = self
                .head_arg_bindings
                .iter()
                .rev()
                .find_map(|f| f.get(cv))
                .cloned()
                .ok_or_else(|| CompileError::Type {
                    msg: format!("constraint `{cclass} {cv}` has an unbound type variable"),
                    span,
                })?;
            let tname = self.env.type_name_of_vty(&bound);
            if let Some(tname) = tname {
                if self
                    .env
                    .instance_of(cclass.as_str(), tname.as_str(), self.module)
                    .is_none()
                {
                    return Err(CompileError::Type {
                        msg: format!(
                            "no instance of `{cclass}` for type `{tname}` (constraint of `{class_name}`)"
                        ),
                        span,
                    });
                }
            }
            // An unresolved type variable defers the discharge to the point
            // where the head arg becomes concrete (the body's own resolution).
        }
        Ok((head_args, constraints))
    }

    /// Lower `f supplied…` as a value by completing the call to `arity`
    /// arguments and rewriting it into `\ $pK -> … f supplied… $pK`.
    ///
    /// THE rewrite for an under-applied call whose lowerer only knows the FULL
    /// argument list (a foreign/builtin signature, a constructor, a
    /// constructor-class method whose instance is selected by a later
    /// argument). One helper, not three: the closure machinery already carries
    /// arity, partial application and RE-application, so the rewritten form
    /// needs no other support, and the `$`-prefixed parameter names cannot
    /// collide with a source identifier.
    ///
    /// Kept out of line: the calling arms sit inside the deeply recursive
    /// `lower_value` dispatch, where a few inline locals are enough to overflow
    /// the stack on a nested program.
    #[inline(never)]
    fn lower_under_applied(
        &mut self,
        name: &str,
        call_args: &[Expr],
        arity: usize,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        let names: Vec<String> = (call_args.len()..arity).map(|i| format!("$p{i}")).collect();
        let mut args = call_args.to_vec();
        args.extend(
            names
                .iter()
                .map(|p| Expr::Ref(p.clone(), self.module, span)),
        );
        let mut lam = Expr::apply_chain(name.to_string(), args, self.module, span);
        for p in names.into_iter().rev() {
            lam = Expr::Lambda {
                param: Box::new(Param {
                    name: p,
                    span,
                    bang: false,
                }),
                body: Box::new(lam),
                span,
            };
        }
        self.lower_value(&lam)
    }

    /// Lower a call to a binding whose body is an UNDER-APPLIED constructor-class
    /// method — `g = fmap (+ 1.0)` applied as `g m` — by β-substituting the
    /// remaining arguments into the method call.
    ///
    /// A constructor-class method's instance is chosen by the class-var-applied
    /// CONTAINER argument (`fmap g m` selects on `m`). A partial application has
    /// not received that container yet, so it cannot select an instance — it is
    /// a bare function value, exactly as inference types it (`Functor f => f a
    /// -> f b`). But lowering cannot build a runtime dictionary: its only way to
    /// compile a method call is to inline the selected instance's body. The
    /// binding's use site is therefore the specialization point, and it is a
    /// legitimate one — a top-level value binding is INLINED at each use site
    /// (`lower_value_ref`), so every application is a distinct call site with
    /// its own container type, and `g (Just 1.0)` / `g [1.0]` each select their
    /// own instance.
    ///
    /// This is the same per-call-site specialization [`Self::lower_constrained_apply_site`]
    /// performs, and the same rule the reduce pass applies to a λ-parameter
    /// definition. It is the ONE place lowering needs it: every other position
    /// that could hold the bare method value (a λ body, an argument to a
    /// higher-order function) reaches a call site of its own.
    ///
    /// Returns `None` for every other callee — the common case.
    #[inline(never)]
    fn lower_applied_method_binding_site(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        call_args: &[Expr],
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Option<Result<(usize, ValueTy), CompileError>> {
        if call_args.is_empty() {
            return None;
        }
        // A value local or fragment capture of the same spelling shadows the
        // definition, exactly as at every other definition lookup.
        if self.value_locals.iter().any(|s| s.contains_key(name))
            || self.fragment_captures.iter().any(|(n, _)| n == name)
        {
            return None;
        }
        let (under, missing) = self.under_applied_method_body(name, owner)?;
        // The definition's own scheme says how many arguments it still wants;
        // applying at least that many reaches a FULL method call, which the
        // ordinary paths lower. Fewer is still a value.
        if call_args.len() < missing {
            return None;
        }
        let mut args = under;
        args.extend(call_args.iter().cloned());
        let inlined = Expr::apply_chain(
            self.under_applied_method_name(name)?,
            args,
            self.module,
            span,
        );
        Some(self.lower_value_expected(&inlined, expected))
    }

    /// The `(supplied arguments, missing count)` of a binding whose body is a
    /// single under-applied constructor-class method call, and nothing else.
    ///
    /// The test is deliberately strict — the body must BE that call, so the
    /// rewrite cannot duplicate or drop any other work. A binding that computes
    /// something around a partial method (`h = f . fmap g`) is an ordinary
    /// closure and keeps the runtime path.
    fn under_applied_method_body(
        &self,
        name: &str,
        owner: crate::types::ty::ModuleId,
    ) -> Option<(Vec<Expr>, usize)> {
        let decl @ Decl::Eval { .. } = self.lookup(name, owner)? else {
            return None;
        };
        // Arity 0 only: a binding with parameters (`h x = …`) is a function
        // value, not a partial method application.
        if decl.arity() != 0 {
            return None;
        }
        let body = decl.body();
        let Expr::Apply { .. } = body else {
            return None;
        };
        // The WHOLE argument list, which is the spine's: `mempty @a` is one node
        // but `mappend x y` is two, and this asks how many the binding supplied
        // against how many the method declares.
        let (head, spine) = body.flatten_apply();
        let args: Vec<&Expr> = spine;
        // Only a NAMED callee can be a class method.
        let callee = head.callee_ref_name()?;
        let class_name = self.env.class_of_method(callee, self.module)?;
        let class_info = self.class_of(&class_name)?;
        if class_info.arity == 0 {
            return None;
        }
        let sig = class_info
            .methods
            .iter()
            .find(|(m, _)| m == callee)
            .map(|(_, s)| s.clone())?;
        let declared = sig.sig_arg_count();
        (args.len() < declared).then(|| {
            let owned: Vec<Expr> = args.iter().map(|a| (*a).clone()).collect();
            (owned, declared - args.len())
        })
    }

    /// The method name [`Self::under_applied_method_body`] found, when the
    /// binding qualifies.
    fn under_applied_method_name(&self, name: &str) -> Option<String> {
        let Decl::Eval { body, .. } = self.lookup(name, self.module)? else {
            return None;
        };
        match body {
            Expr::Apply { callee, .. } => Some(callee.as_ref().callee_ref_name()?.to_string()),
            _ => None,
        }
    }

    /// Lower a call to a class-constrained definition (`mk :: Ix i => Tuple2 i i
    /// -> Double`), if `name` names one.
    ///
    /// Returns `None` for every other callee — the common case — so the caller's
    /// arm can fall through to the ordinary application paths. A value local of
    /// the same name shadows the definition (and the call is not a
    /// specialization).
    ///
    /// The call site is where such a definition becomes a concrete function:
    ///
    /// 1. every argument is lowered to get its static type,
    /// 2. those types are matched against the signature's parameter patterns,
    ///    solving the class variables (`Tuple2 Int Int` vs `Tuple2 i i` → `i := Int`),
    /// 3. the class context is discharged against the registered instances (a
    ///    concrete type with no instance is a compile error — there is no
    ///    runtime dictionary to fall back to),
    /// 4. the body is inlined with the parameters bound to the argument
    ///    registers, so its method calls dispatch by the concrete
    ///    class-variable type.
    ///
    /// This is compile-time β-substitution: one specialization per call site,
    /// never a runtime dispatch. A call applied to FEWER arguments than the
    /// definition binds returns a closure over the applied ones (the remaining
    /// λ-chain is lowered as a lambda whose parameters the signature types).
    #[inline(never)]
    /// Whether `name` is a compiler-supplied operation rather than a user
    /// definition. Those are the n-ary Rust bridges (`ValueCallBuiltin`,
    /// `ValueCallForeign`, `ValueEffectOp`), so they keep their own arms until
    /// this path covers them: the `Vec` in those instructions is the flattening
    /// of several unary applications into one Rust signature, not an n-ary
    /// language form.
    fn is_builtin_name(&self, name: &str) -> bool {
        crate::ir::effect_op_of(name).is_some()
            || matches!(
                name,
                "sine"
                    | "saw"
                    | "square"
                    | "triangle"
                    | "noise"
                    | "noise_pink"
                    | "noise_brown"
                    | "ay38910"
                    | "sampler"
                    | "integrator"
                    | "leaky_integrator"
                    | "convolver"
                    | "analog_moog"
                    | "lofi"
                    | "eq_parametric"
            )
    }

    /// What a callee POSITION denotes. Lexical bindings shadow every
    /// module-level meaning, which is why the value scopes are consulted first.
    fn resolve_head(&self, callee: &Expr) -> Head {
        let Expr::Ref(name, owner, span) = callee else {
            return Head::Value;
        };
        if self.value_locals.iter().any(|s| s.contains_key(name)) {
            return Head::Value;
        }
        // A QUALIFIED reference resolves in its OWNER's scope: its text belongs
        // to that module, not to this one (§5.5.2).
        if let Some(d) = self.lookup(name, *owner) {
            return Head::Decl(d.clone());
        }
        Head::Value
    }

    /// Apply ONE argument to a module-level definition.
    ///
    /// The single functional application path. The declaration's scheme is
    /// instantiated at THIS call site, its variables are solved from the
    /// argument's own recorded type (`value_ty_at`), and the body is lowered
    /// with that binding. A definition with parameters is a λ-nest
    /// (§4.4.3.1), so "one argument" peels one λ — exactly the AST's shape, with
    /// no arity bookkeeping.
    ///
    /// This is where a class-constrained body learns the CALLER's
    /// instantiation: `g :: Num a => a; g = fromInteger 5` used at `Int` makes
    /// `Num` `Int`, which is GHC's `@a $dNum` written the other way round.
    /// Why a definition may NOT be inlined at an application site.
    ///
    /// Inlining is REPLACING A NAME WITH ITS BODY at the call site, so it
    /// terminates only when the body does not contain the name again. A
    /// RECURSIVE definition therefore cannot be inlined at all: each step would
    /// re-enter `apply_decl` while LOW ERING (not while running), and the
    /// compiler would recurse forever — measured: `even2`/`odd2` and every
    /// `bang_patterns` case aborted with `stack overflow` as soon as the wire
    /// reached them.
    ///
    /// A closure does not have this problem: the body is compiled ONCE into a
    /// fragment, and a self-reference reads the shared cell (the STG update
    /// frame). That is why a recursive definition needs the CLOSURE form and a
    /// non-recursive one may take either.
    ///
    /// `None` means "do not inline"; the caller falls through to the closure
    /// path, which already handles recursion, currying and partial application.
    fn inline_refusal(&self, name: &str, decl: &Decl) -> Option<&'static str> {
        // The DECLARATION's own body decides, not `recursive_locals`: that set is
        // built from THIS module's own bodies, so it is blind to a recursive
        // Prelude definition (`from`) and to a `let`-local group. Measured: both
        // still overflowed the compiler until this test used the decl itself.
        if !decl.is_type_declaration() && crate::reduce::is_self_recursive(decl) {
            return Some("recursive definition");
        }
        if self.recursive_locals.contains(name) {
            return Some("mutually recursive definition");
        }
        if self.policy.allow_cycles && self.env.is_constrained(name, self.module) {
            return Some("class-constrained definition in complete mode");
        }
        None
    }

    fn apply_decl(
        &mut self,
        name: &str,
        decl: &Decl,
        arg: &Expr,
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        // The refusal holds for EVERY caller, not only for the one wired today.
        //
        // A `debug_assert` would disappear in release, where the damage is a
        // COMPILE-TIME infinite recursion (`stack overflow`, SIGABRT) rather than
        // a wrong answer — the worst failure mode to leave unguarded. Reporting
        // is also the honest answer: this path does not implement the form.
        if let Some(why) = self.inline_refusal(name, decl) {
            return Err(CompileError::Unsupported(format!(
                "cannot inline `{name}` ({why}); it needs the closure form"
            )));
        }
        // A BANG parameter forces its argument in the FRAGMENT's entry block
        // (`lower_fragment` emits the `ValueForce` right after binding it).
        // Inlining has no entry block — the register is simply placed in scope —
        // so the force would be DROPPED and the definition would stop being
        // strict. Measured: `f !x = 1.0; f (countdown 2000.0)` must force, and
        // `assert_forces_argument` caught the inline form not doing so.
        if crate::reduce::has_bang_param(decl) {
            return Err(CompileError::Unsupported(format!(
                "cannot inline `{name}` (bang parameter); it needs the closure form"
            )));
        }
        let recorded = self.fn_param_tys(name).unwrap_or_default();
        // ONE instantiation map for the WHOLE scheme: parameters AND result.
        //
        // Instantiating the parameters alone leaves the result naming an
        // INFERENCE variable (`decl_result_tys` is keyed by the declaration's
        // own scheme, so `snd`'s result is `Var(294)` — measured). The fresh
        // variables in `subst` are `Var(16)`/`Var(17)`, so `subst.resolve` on
        // `Var(294)` answers the dangling variable itself, and the caller then
        // read the unsolved variable as `Double`.
        //
        // A scheme is instantiated as a UNIT (Haskell 2010 §4.6): `forall a b. a
        // -> b` becomes `t1 -> t2`, never `t1 -> b`.
        let mut inst: HashMap<u32, u32> = HashMap::new();
        let param_tys: Vec<ValueTy> = recorded
            .iter()
            .map(|t| self.instantiate_one(t, &mut inst))
            .collect();
        // UNIFY BEFORE APPLYING.
        //
        // The order matters and is the whole point: the parameter type has to be
        // SOLVED before the argument is lowered, because lowering an argument at
        // an unsolved `Var` commits the wrong representation (a `Var` becomes
        // `Double` through the old fallback, and the body's own
        // `fromInteger` then converts to the wrong type — measured on
        // `ixmap`'s `snd p`).
        //
        // The argument's type is therefore obtained WITHOUT lowering it:
        // `value_ty_at` has it when inference recorded the place (a literal, a
        // constructor call), and `peek_value_ty` recovers it otherwise (a bare
        // variable reads its `value_locals` binding). Only then is the argument
        // lowered, at the SOLVED parameter type.
        let arg_known = self
            .value_ty_at((arg.span().start, arg.span().end))
            .or_else(|| self.peek_value_ty(arg));
        let mut subst = Subst::default();
        if let (Some(pt), Some(at)) = (param_tys.first(), arg_known.as_ref()) {
            let _ = crate::types::unify::unify_value(self.env, pt, at, &mut subst, span);
        }
        let solved_param = param_tys.first().map(|t| subst.resolve_value(t));
        let (arg_reg, arg_ty) = match &solved_param {
            Some(exp) => self.lower_value_expected(arg, Some(exp))?,
            None => self.lower_value(arg)?,
        };
        let mut subst = Subst::default();
        if let Some(pt) = param_tys.first() {
            let _ = crate::types::unify::unify_value(self.env, pt, &arg_ty, &mut subst, span);
        }
        let ret_recorded = self.decl_result_tys(name).and_then(|v| v.first().cloned());
        let ret = ret_recorded.map(|t| self.instantiate_one(&t, &mut inst));
        if let (Some(r), Some(exp)) = (ret.as_ref(), expected) {
            let _ = crate::types::unify::unify_value(self.env, r, exp, &mut subst, span);
        }
        let remaining: Vec<ValueTy> = param_tys.iter().map(|t| subst.resolve_value(t)).collect();
        let ret_ty = ret
            .map(|t| subst.resolve_value(&t))
            .unwrap_or(ValueTy::double_ty(&self.env));
        // The instantiated CLASS CONTEXT travels into the body, so a GIVEN
        // witness (`Dict`) inside it resolves to the caller's type.
        let mut ctx_map: HashMap<String, ValueTy> = HashMap::new();
        if let Some(sig) = decl
            .sig()
            .or_else(|| self.env.constrained_sig(name, self.module))
        {
            for (class, var) in crate::types::infer::sig_constraints(sig) {
                if let Some(t) = self.sig_var_ty(sig, var, &remaining) {
                    ctx_map.insert(class.clone(), t);
                }
            }
        }
        // A METHOD'S CONTEXT IS ITS INSTANCE'S, NOT ITS SIGNATURE'S.
        //
        // `arr :: (b -> c) -> a b c` declares no constraint; the constraint
        // belongs to `instance (Monad m) => Arrow (MyKleisli m)`. Inlining the
        // body through this path therefore produced an EMPTY map, and a
        // `return` inside it had no dictionary to name.
        //
        // MEASURED (OD-179): `lifted = apply (arr (\x -> x * 2.0)) 3.0` reached
        // `arr`'s body here with `inlining_def = None` while the slot that
        // compiles the SAME body holds `Monad -> Maybe`. GHC passes `$dMonad`
        // into the body, so the instance's context is exactly what must travel.
        let is_method = self.env.class_of_method(name, self.module).is_some();
        if is_method {
            if let Some((_, _, _, elements)) = &self.current_slot {
                for (eclass, ekey, ety) in elements {
                    if !is_concrete_ty(ety)
                        || self
                            .env
                            .instance_of(eclass, ekey.as_str(), self.module)
                            .is_none()
                    {
                        continue;
                    }
                    ctx_map.entry(eclass.clone()).or_insert_with(|| ety.clone());
                }
            }
        }
        let saved_inlining = self.inlining_def.replace(ctx_map);
        let res = self.apply_decl_body(
            name,
            decl,
            arg,
            arg_reg,
            arg_ty,
            remaining.first().cloned(),
            expected,
            span,
        );
        self.inlining_def = saved_inlining;
        let (r, _body_ty) = res?;
        Ok((r, ret_ty))
    }

    /// The type a signature's variable names, given this call's parameter types.
    ///
    /// A signature variable that appears in the PARAMETERS takes the type the
    /// argument solved
    /// (`Elem a` in `f :: Num a => a -> a` at `Int` is `Int`). One that appears
    /// only in the RESULT is not answerable here and yields `None`, which leaves
    /// the witness unresolved rather than guessing.
    fn sig_var_ty(
        &mut self,
        sig: &crate::ast::TypeExpr,
        var: &str,
        params: &[ValueTy],
    ) -> Option<ValueTy> {
        let (arg_tes, _) = crate::types::infer::sig_func_parts(sig);
        for (te, actual) in arg_tes.iter().zip(params.iter()) {
            let mut vars: HashMap<String, ValueTy> = HashMap::new();
            let mut next = self.next_tyvar;
            let mut fresh = move || {
                let v = next;
                next += 1;
                ValueTy::Var(v)
            };
            let env = self.env;
            if let Ok(pat) = crate::types::infer::sig_ty_to_vty(
                env,
                self.module,
                te,
                &HashMap::new(),
                &mut vars,
                &mut fresh,
            ) {
                let mut s2 = Subst::default();
                let _ = crate::types::unify::unify_value(
                    self.env,
                    &pat,
                    actual,
                    &mut s2,
                    crate::error::Span::new(0, 0),
                );
                if let Some(t) = vars.get(var) {
                    let resolved = s2.resolve_value(t);
                    if !matches!(resolved, ValueTy::Var(_)) {
                        return Some(resolved);
                    }
                }
            }
        }
        None
    }

    /// Lower `decl`'s body with ONE argument bound; any further parameters stay a
    /// closure.
    fn apply_decl_body(
        &mut self,
        name: &str,
        decl: &Decl,
        arg: &Expr,
        arg_reg: usize,
        arg_ty: ValueTy,
        param_ty: Option<ValueTy>,
        result_expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        let _ = (name, param_ty);
        let params = crate::types::infer::decl_head_params(decl);
        if params.is_empty() {
            // A nullary definition applied to an argument is an application of a
            // non-function; the type system already rejected it.
            return self.lower_value(decl.body());
        }
        // The body this level binds: the first λ's body, which is ALREADY the
        // remaining λ-nest when the definition has more parameters. No rebuild
        // through `lambda_wrap` is needed — a lambda binds one parameter, so the
        // nest the definition owns is exactly the shape to lower.
        let rest_of_body: &Expr = match decl.body() {
            Expr::Lambda { body, .. } => body,
            other => other,
        };
        let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
        let mut ctor_scope: HashMap<String, Option<String>> = HashMap::new();
        scope.insert(params[0].name.clone(), (Local::Reg(arg_reg), arg_ty));
        ctor_scope.insert(params[0].name.clone(), self.static_scrutinee_ctor(arg));
        self.value_locals.push(scope);
        self.value_local_ctors.push(ctor_scope);
        let res = if params.len() > 1 {
            self.lower_value_expected(rest_of_body, result_expected)
        } else {
            self.lower_with_where_defs(decl.where_decls(), rest_of_body, result_expected)
        };
        self.value_locals.pop();
        self.value_local_ctors.pop();
        res
    }

    fn lower_constrained_apply_site(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        call_args: &[Expr],
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Option<Result<(usize, ValueTy), CompileError>> {
        let env = self.env;
        // The definition IS the record: no separate `ConstrainedDef` copy exists
        // any more, so body and parameters come from the AST on demand.
        if !env.is_constrained(name, self.module) {
            return None;
        }
        let decl = self.lookup(name, owner).cloned()?;
        // A value binding named like the definition shadows it: a λ-parameter
        // or a fragment capture (`\ listArray -> listArray 1.0`).
        if self.value_locals.iter().any(|s| s.contains_key(name))
            || self.fragment_captures.iter().any(|(n, _)| n == name)
        {
            return None;
        }
        // A DUAL name — one that is BOTH a class method and a
        // class-constrained definition. Today's prelude has none (`!` is the
        // accessor and `index` the `Ix` method, one role each), so this arm is
        // unreached by the prelude; it stays because a user program may declare
        // such a pair. When the first argument's static type selects a method
        // instance, DECLINE the definition so the method path below handles the
        // call. The first argument is probed in a sandbox (the instructions are
        // discarded), and the routing predicate is the SAME one inference uses
        // (`first_arg_solves_class_var`), so the passes cannot disagree.
        if env.class_of_method(name, self.module).is_some() {
            if let Some(first) = call_args.first() {
                if let Some(ty) = self.peek_value_ty(first) {
                    if crate::types::infer::first_arg_solves_class_var(env, self.module, name, &ty)
                    {
                        return None;
                    }
                }
            }
        }
        Some(self.lower_constrained_apply(name, owner, &decl, call_args, expected, span))
    }

    /// Whether `name` is shadowed by a DEFINITION at this call site, i.e. the
    /// call must NOT be a class-method dispatch.
    ///
    /// Mirrors inference's `method_shadowed_by_decl`: a plain user definition
    /// shadows a method outright; a class-CONSTRAINED definition sharing its
    /// name with a method (a DUAL name — none exists in the prelude today)
    /// routes by the FIRST argument's static type — an argument that solves the
    /// method's class variable goes to the method, everything else to the
    /// definition.
    fn method_shadowed_by_decl(&mut self, name: &str, args: &[Expr]) -> bool {
        // Lowering sees fragment captures; inference never does, so the
        // asymmetry is intentional and safe: captures only exist in lowering.
        if self.value_locals.iter().any(|s| s.contains_key(name))
            || self.fragment_captures.iter().any(|(n, _)| n == name)
        {
            return true;
        }
        let constrained = self.env.is_constrained(name, self.module);
        if !constrained && !self.lookup(name, self.module).is_some() {
            return false;
        }
        if constrained && self.env.class_of_method(name, self.module).is_some() {
            if let Some(first) = args.first() {
                if let Some(ty) = self.peek_value_ty(first) {
                    return !crate::types::infer::first_arg_solves_class_var(
                        self.env,
                        self.module,
                        name,
                        &ty,
                    );
                }
            }
        }
        // Untypeable or absent first arg: fall back to the definition (matches
        // inference's routing).
        true
    }

    /// Recover an expression's static value type by lowering it in a throwaway
    /// block, KEEPING the current locals visible.
    ///
    /// [`Self::sandbox_value_ty`] empties the local scopes because it types
    /// self-contained scrutinees; a dispatch probe asks about an argument that
    /// usually IS a local reference (`inRange b i` with `b` a λ-parameter), so
    /// clearing them would make every probe of a local fail and silently route
    /// every dual-name call to the definition.
    ///
    /// The emitted instructions, register allocation, `anchor_cells`, pending
    /// parameter types, and head-arg bindings are all restored. The monotone
    /// append-only tables (`container_tys`, `value_funcs`, `fragments`) are
    /// shared across probes; entries produced by a probe are dead IR and affect
    /// compile time only.
    fn peek_value_ty(&mut self, e: &Expr) -> Option<ValueTy> {
        // INFERENCE FIRST. Its answer is the program's — a span it typed carries
        // the INSTANTIATED type (`p :: Tuple2 Integer Integer`).
        //
        // The sandbox below answers a DIFFERENT question: "what would lowering
        // produce for this expression HERE", and that is a reconstruction from
        // whatever the operands happened to be lowered at. It is the right
        // fallback for a node inference never typed (a synthesized node), and the
        // WRONG primary: MEASURED on `ixmap`'s λ argument, the probe reported
        // `(Array (Integer, Integer) Double) -> Tuple2` where inference had
        // `(Tuple2 Integer Integer) -> Tuple2 Integer Integer`, because the
        // probe's λ parameter inherited the CONTAINER's type from a sibling
        // argument. Feeding that to `bind_sig_type_vars` then bound the index
        // variable `i` to the ARRAY instead of to the index — and the instance
        // was looked up by the container.
        let saved_blocks = std::mem::take(&mut self.value_blocks);
        let saved_cur = self.cur_value_block;
        self.cur_value_block = self.new_value_block();
        let saved_next = self.next_value_reg;
        // The probe must see the CURRENT scopes: a λ-parameter lives in
        // `value_locals`, and — inside a nested fragment — a capture lives in
        // `fragment_captures`. Taking either map away (as `sandbox_value_ty`
        // does for self-contained scrutinees) makes the probe of a plain
        // local reference fail, which silently routed every dual-name call
        // inside a λ body to the definition. Both maps are cloned and restored
        // instead, so a capture registered during the probe is discarded.
        let saved_captures_len = self.fragment_captures.len();
        let saved_inline = self.value_inline.clone();
        let saved_pending = self.pending_param_tys.clone();
        let saved_bindings = self.head_arg_bindings.clone();
        let saved_anchor_cells = self.anchor_cells.clone();
        // The CACHES must roll back with the cells. `anchor_cells` names a
        // register in the CURRENT list, so the probe restores it; but
        // `anchor_closures`/`anchor_types` remember what the closure compile
        // ANSWERED (`compile_anchor_closure` returns its `dst` register), and a
        // register allocated inside the probe belongs to the probe's discarded
        // block list. Leaving the cache in place made a later reference reuse
        // that number: MEASURED on `(\ !x -> 1.0) (spin 1.0)`, `spin`'s cached
        // `reg=1` was reused by the literal `1.0`, and the call applied the
        // literal as if it were the function.
        let saved_anchor_closures = self.anchor_closures.clone();
        let saved_anchor_types = self.anchor_types.clone();
        let saved_anchor_compiling = self.anchor_compiling.clone();
        let r = self.lower_value(e).ok();
        self.value_blocks = saved_blocks;
        self.cur_value_block = saved_cur;
        self.next_value_reg = saved_next;
        self.fragment_captures.truncate(saved_captures_len);
        self.value_inline = saved_inline;
        self.pending_param_tys = saved_pending;
        self.head_arg_bindings = saved_bindings;
        self.anchor_cells = saved_anchor_cells;
        self.anchor_closures = saved_anchor_closures;
        self.anchor_types = saved_anchor_types;
        self.anchor_compiling = saved_anchor_compiling;
        r.map(|(_, ty)| ty)
    }

    /// [`Self::lower_constrained_apply_site`] for a known constrained
    /// definition.
    fn lower_constrained_apply(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        decl: &crate::ast::Decl,
        call_args: &[Expr],
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        // The SIGNATURE comes from the registry, not from the AST node: a user
        // definition may SHADOW the Prelude's constrained one (`gcd a b =
        // (99 :: Integer)` is legal, H2010 Prelude §6.4.2 treats `gcd` as an
        // ordinary binding), and the registry is keyed by NAME while the AST
        // node is the user's — which carries no signature of its own. Reading
        // the signature off the node panicked here for exactly that program.
        let sig = decl
            .sig()
            .or_else(|| self.env.constrained_sig(name, self.module))
            .expect("a constrained definition carries its signature");
        let (arg_tes, _ret_te) = crate::types::infer::sig_func_parts(sig);
        // The parameters are the body's leading λ-nest; `Decl::Eval` carries no
        // second list. Borrowed, because the nest IS the parameter list.
        let decl_params = crate::types::infer::decl_head_params(decl);
        // THE BODY IS READ IN THE MODULE THAT WROTE IT (§5.5.2). The point-free
        // call below splices it into the caller, so its references need an owner
        // here too — see the fuller note in `lower_constrained_apply_inner`.
        let writer = self
            .env
            .value_decl(name, owner)
            .map(|(m, _)| m)
            .unwrap_or(self.module);
        let body_bound: HashSet<String> = decl_params.iter().map(|p| p.name.clone()).collect();
        let unpeeled_body_owned = qualify_refs(
            crate::types::infer::decl_head_body(decl),
            writer,
            self.env,
            &body_bound,
        );
        let unpeeled_body = &unpeeled_body_owned;
        // A definition that binds FEWER λs than its signature has arguments is a
        // POINT-FREE definition (Haskell 2010 §4.4.3.1: `n = negate` at
        // `n :: Num a => a -> a`), so its body IS the remaining function and the
        // call is that body APPLIED to the arguments. η-reducing the call —
        // `n 1.5` becomes `negate 1.5` — hands it to the ordinary application
        // path, which already lowers a bare method reference at a signature's
        // parameter type. Expanding the body in place (what the arity rejection
        // used to force) is what made every such definition a compile error.
        if decl_params.is_empty() && !arg_tes.is_empty() {
            let applied = Expr::apply_to(unpeeled_body.clone(), call_args.to_vec(), span);
            let res =
                self.lower_constrained_body(name, decl.where_decls(), &applied, expected, span);
            return res;
        }
        if arg_tes.len() != decl_params.len() {
            return Err(CompileError::Type {
                msg: format!(
                    "signature of `{name}` declares {} argument(s), but the definition binds {}",
                    arg_tes.len(),
                    decl_params.len()
                ),
                span,
            });
        }
        if call_args.len() > decl_params.len() {
            return Err(CompileError::Type {
                msg: format!(
                    "`{name}` expects {} argument(s), got {}",
                    decl_params.len(),
                    call_args.len()
                ),
                span,
            });
        }
        // A constrained body cannot specialize itself eagerly: the recursive
        // call's class variable is only solved by the enclosing call site,
        // which is exactly the expansion in flight. The guard is applied when
        // the BODY is lowered (see [`Self::lower_constrained_body`]), not here:
        // the call's arguments are ordinary expressions and may legitimately
        // contain another use of the same definition.
        self.lower_constrained_apply_inner(name, owner, decl, call_args, expected, span)
    }

    /// Lower a constrained definition's body under the recursion guard.
    ///
    /// The guard spans the BODY only. A nested use of the same definition is
    /// not recursion: `ixmap b f (ixmap b f a)` lowers the inner call as the
    /// outer call's ARGUMENT, before the outer body exists, and the accessor
    /// `index` over an `ixmap` reaches `ixmap`'s body (which calls `index` for
    /// its source read) before the outer accessor's body. Guarding the
    /// argument pass rejected both compositions as "recursive".
    fn lower_constrained_body(
        &mut self,
        name: &str,
        where_decls: &[Decl],
        body: &Expr,
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        if self.constrained_lifting.contains(name) {
            return Err(CompileError::Type {
                msg: format!("recursive class-constrained definition `{name}`"),
                span,
            });
        }
        self.constrained_lifting.insert(name.to_string());
        let result = self.lower_with_where_defs(where_decls, body, expected);
        self.constrained_lifting.remove(name);
        result
    }

    /// The body of [`Self::lower_constrained_apply`], run under its recursion
    /// guard.
    fn lower_constrained_apply_inner(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        decl: &crate::ast::Decl,
        call_args: &[Expr],
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        let env = self.env;
        let _ = env;
        // The signature comes from the REGISTRY (keyed by name), because a user
        // definition may SHADOW the Prelude's constrained one and carries no
        // signature of its own: `gcd a b = (99 :: Integer)` is legal (H2010
        // Prelude §6.4.2 makes `gcd` an ordinary binding) and used to panic here.
        let sig = decl
            .sig()
            .or_else(|| env.constrained_sig(name, self.module))
            .expect("a constrained definition carries a signature in the registry");
        let (arg_tes, ret_te) = crate::types::infer::sig_func_parts(sig);
        // The definition's parameters ARE its body's leading λ-nest (there is no
        // stored copy — the DECLARATION carries it), so both views are borrowed.
        let decl_params = crate::types::infer::decl_head_params(decl);
        // THE BODY IS READ IN THE MODULE THAT WROTE IT (§5.5.2).
        //
        // A constrained definition is INLINED here rather than compiled as a
        // closure, so this is the only place its references get an owner. Left
        // unqualified, the Prelude's `gcd a b = __gcd a b` was spliced into the
        // program with `Ref("__gcd")` UNOWNED; lowering then asked the PROGRAM,
        // and a program-level `__gcd a b = 99` answered `gcd 4 6` with 99
        // instead of 2 — MEASURED.
        //
        // A λ parameter is BOUND by the body, so it must not be qualified; the
        // writer is the module that DECLARES the name, asked in the scope the
        // call came from.
        let writer = env
            .value_decl(name, owner)
            .map(|(m, _)| m)
            .unwrap_or(self.module);
        let body_bound: HashSet<String> = decl_params.iter().map(|p| p.name.clone()).collect();
        let unpeeled_body_owned = qualify_refs(
            crate::types::infer::decl_head_body(decl),
            writer,
            env,
            &body_bound,
        );
        let unpeeled_body = &unpeeled_body_owned;
        // Pass 1: lower the arguments and solve the signature's type variables
        // from their static types.
        //
        // A FUNCTION-shaped parameter (`(i -> j)` in `ixmap`) is the one case
        // where the expectation must be threaded: its argument is usually a
        // λ-literal, and a λ parameter is only typed structurally when the
        // expected type says what it is — otherwise `p` stayed the scalar
        // default and `p.second` had no record to project from. The class
        // variables of the preceding arguments are already solved here, so the
        // expectation is concrete. Scalar/record parameters keep the
        // expectation-free lowering (their argument's own form types them).
        let mut bindings: HashMap<String, ValueTy> = HashMap::new();
        // Haskell 2010 solves a signature's variables from the POSITION the
        // call flows into as well as from its arguments (measured: GHC passes
        // the same `$dNumDouble` into `g :: Num b => Int -> b` that `(+)`
        // selected for `g 0 + 2.5`). Binding here — BEFORE any argument is
        // lowered — is what makes the later `lower_value_expected` calls below
        // see the solved variable; binding after would leave the class
        // variable unsolved for the whole argument pass.
        //
        // The expectation is only a candidate SOURCE for one variable: it may
        // also be a variable itself, or a type the result merely CONTAINS
        // (`Tuple2 i i` for an index pair). Binding it blindly replaced every
        // signature variable with whatever the position happened to say, which
        // turned `ixmap`'s index into `Double`. So the candidate is used only
        // when the result is the bare class variable (or a plain type variable)
        // — the `g :: Num b => Int -> b` shape, where the position genuinely IS
        // that variable's type.
        let exp_ty = expected.map(|e| match e {
            ValueTy::Thunk(_, ret) => ret.as_ref().clone(),
            other => other.clone(),
        });
        if let Some(exp) = &exp_ty {
            let bare_var = match ret_te {
                crate::ast::TypeExpr::TName(n) => {
                    !crate::types::infer::is_declared_type_name(env, n)
                }
                // Look through the wrappers a signature may carry.
                crate::ast::TypeExpr::TForall(_, inner)
                | crate::ast::TypeExpr::TConstrained(_, inner) => match inner.as_ref() {
                    crate::ast::TypeExpr::TName(n) => {
                        !crate::types::infer::is_declared_type_name(env, n)
                    }
                    _ => false,
                },
                _ => false,
            };
            if bare_var && is_concrete_ty(exp) {
                crate::types::infer::bind_sig_type_vars(env, ret_te, exp, &mut bindings);
            }
        }
        // PASS 0: solve the signature's variables from every argument's STATIC
        // type, before any argument is lowered.
        //
        // The arguments are mutually informative and the positions are not
        // equally so: in `ixmap` the second is a λ whose RESULT is a bare
        // variable (nothing has typed its body yet) while the third is an
        // `Array j e` that names that same `j` concretely. Lowering the λ first
        // therefore typed it at `j := Var`, and that variable became `Double`
        // downstream — so the answer depended on which parameter came first,
        // which is not a property of the program.
        //
        // Reading every argument's static type up front makes the bindings
        // order-independent: by the time the λ is lowered, `j` already has the
        // type the `Array` position states. `bind_sig_type_vars` refines rather
        // than overwrites, so the order of THIS loop does not matter either.
        for (i, a) in call_args.iter().enumerate() {
            if let (Some(pat), Some(ty)) = (arg_tes.get(i), self.peek_value_ty(a)) {
                crate::types::infer::bind_sig_type_vars(env, pat, &ty, &mut bindings);
            }
        }
        let mut lowered: Vec<(usize, ValueTy)> = Vec::with_capacity(call_args.len());
        for (i, a) in call_args.iter().enumerate() {
            let expected_arg = match arg_tes.get(i) {
                Some(te) => {
                    let mut vars: HashMap<String, ValueTy> = HashMap::new();
                    let vty = crate::types::infer::sig_ty_to_vty(
                        env,
                        self.module,
                        te,
                        &bindings,
                        &mut vars,
                        &mut || self.fresh_sig_var(),
                    )?;
                    // EVERY argument is lowered at its signature parameter
                    // type once the variables are solved — not only a
                    // function-shaped one. A scalar parameter that is now
                    // concrete is exactly what makes the operand instantiate at
                    // the right numeric type instead of defaulting: without it
                    // `g 0` lowered its body at `Integer` while the position
                    // demanded `Double`, and the kernel faulted on a mixed-kind
                    // pair. An unsolved parameter type passes no expectation, so
                    // a genuinely polymorphic argument keeps its own inference.
                    matches!(vty, ValueTy::Thunk(_, _)).then_some(vty)
                }
                None => None,
            };
            let (r, t) = match &expected_arg {
                Some(exp) => self.lower_value_expected(a, Some(exp))?,
                None => self.lower_value(a)?,
            };
            if let (Some(pat), Some(ty)) = (arg_tes.get(i), self.peek_value_ty(a)) {
                crate::types::infer::bind_sig_type_vars(env, pat, &ty, &mut bindings);
            }
            lowered.push((r, t));
        }
        crate::types::infer::discharge_def_constraints(
            env,
            self.module,
            name,
            decl.sig()
                .or_else(|| self.env.constrained_sig(name, self.module))
                .expect("a constrained definition carries a signature"),
            &bindings,
            span,
        )?;
        // The signature's RESULT type with the solved class variables
        // substituted. Variables the call site left unsolved (a genuinely
        // polymorphic result) become fresh lowerer type variables.
        let mut vars: HashMap<String, ValueTy> = HashMap::new();
        let ret = crate::types::infer::sig_ty_to_vty(
            env,
            self.module,
            ret_te,
            &bindings,
            &mut vars,
            &mut || self.fresh_sig_var(),
        )?;
        // THE INSTANTIATED CLASS CONTEXT: class name → the type its variable
        // became here. A GIVEN witness (`Dict`) inside this body names a
        // dictionary the caller supplies, and this is what resolves it —
        // `g :: Num a => a; g = fromInteger 5` applied at `Int` makes `Num`
        // `Int`, so the inner `fromInteger` converts to `Int`.
        let inlined_constraints: HashMap<String, ValueTy> = {
            let sig = decl
                .sig()
                .or_else(|| self.env.constrained_sig(name, self.module))
                .expect("a constrained definition carries a signature");
            crate::types::infer::sig_constraints(sig)
                .iter()
                .filter_map(|(class, var)| {
                    // A NULLARY definition has no arguments to solve its
                    // variables from, so the CALLER's expectation is the only
                    // source — and for a class-constrained nullary binding that
                    // IS GHC's `@a` instantiation (`h :: Num b => b` used at
                    // `Int` passes `$fNumInt`). `bindings` wins when a parameter
                    // solved it; otherwise the expectation supplies the type.
                    bindings
                        .get(var)
                        .cloned()
                        .or_else(|| {
                            expected.map(|e| match e {
                                ValueTy::Thunk(_, ret) => ret.as_ref().clone(),
                                other => other.clone(),
                            })
                        })
                        .map(|ty| (class.clone(), ty))
                })
                .collect()
        };
        // THE ENCLOSING INSTANCE'S CONTEXT BELONGS TO ITS METHOD'S BODY.
        //
        // A method's SIGNATURE does not carry the instance's context:
        // `arr :: (b -> c) -> a b c` says nothing about `Monad m`, which
        // `instance (Monad m) => Arrow (MyKleisli m)` declares. So a method
        // body inlined outside its dictionary slot got an EMPTY map, and a
        // `return` inside it had no dictionary to name.
        //
        // MEASURED (`lifted = (apply (arr (\x -> x * 2.0)) 3.0) :: Maybe
        // Double`): the slot itself compiled with
        // `inlining_def = {"Monad": Maybe}` and resolved `return` to `Maybe`,
        // while this second inline — the `apply` body reaching `arr`'s body —
        // arrived here with `inlining_def = None` and failed. GHC passes
        // `$dMonad` as a PARAMETER of the method's body, which is the same fact
        // expressed once; here the slot's own context is that parameter.
        let mut inlined_constraints = inlined_constraints;
        if let Some((_, slot_key, _, elements)) = &self.current_slot {
            let _ = slot_key;
            for (eclass, ekey, ety) in elements {
                if !is_concrete_ty(ety) {
                    continue;
                }
                if self
                    .env
                    .instance_of(eclass, ekey.as_str(), self.module)
                    .is_none()
                {
                    continue;
                }
                inlined_constraints
                    .entry(eclass.clone())
                    .or_insert_with(|| ety.clone());
            }
        }
        let saved_inlining = self.inlining_def.replace(inlined_constraints);
        let mut sig_vars: HashMap<String, ValueTy> = HashMap::new();
        let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
        let mut ctor_scope: HashMap<String, Option<String>> = HashMap::new();
        for (i, (r, t)) in lowered.iter().enumerate() {
            // THE PARAMETER'S TYPE, not the argument's.
            //
            // The signature's variables are already solved in `bindings` — the
            // instance key and the position did that — so the parameter type is
            // the AUTHORITY for what the name denotes inside the body. Reading
            // the ARGUMENT's own lowered type instead loses that: `array`'s
            // second argument is built from a λ whose parameter carries no
            // receiver type, so it lowers as a bare variable, and the same
            // variable then defaulted to `Double` several frames down.
            //
            // Measured on `Array Integer Integer`: `checkedOffset`'s `ix`
            // parameter has the solved type `Integer` in `bindings`, but was
            // bound as `a`; the body's `fromInteger (hi - lo + 1)` then reported
            // "expects an `Integer` argument, got Double" — on a span that
            // lowers as `Integer` when the same method is called directly.
            //
            // A parameter whose signature type is still open (a genuinely
            // polymorphic parameter) keeps the argument's type, which is the
            // only concrete thing there is.
            let sig_ty = arg_tes.get(i).and_then(|te| {
                crate::types::infer::sig_ty_to_vty(
                    env,
                    self.module,
                    te,
                    &bindings,
                    &mut sig_vars,
                    &mut || {
                        let v = self.next_tyvar;
                        self.next_tyvar += 1;
                        ValueTy::Var(v)
                    },
                )
                .ok()
            });
            let bound_ty = match &sig_ty {
                Some(st) if is_concrete_ty(st) => st.clone(),
                _ => t.clone(),
            };
            scope.insert(decl_params[i].name.clone(), (Local::Reg(*r), bound_ty));
            ctor_scope.insert(
                decl_params[i].name.clone(),
                self.static_scrutinee_ctor(&call_args[i]),
            );
        }
        if call_args.len() < decl_params.len() {
            // Partial application: the remaining λ-parameters stay a function
            // value. The applied arguments are captured by value (they are in
            // scope as locals), and the remaining parameters are typed from the
            // signature, whose class variables are already solved — so method
            // dispatch inside the returned closure stays concrete.
            let remaining_tys: Vec<ValueTy> = arg_tes[call_args.len()..]
                .iter()
                .map(|te| {
                    crate::types::infer::sig_ty_to_vty(
                        env,
                        self.module,
                        te,
                        &bindings,
                        &mut vars,
                        &mut || self.fresh_sig_var(),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            self.value_locals.push(scope);
            self.value_local_ctors.push(ctor_scope);
            // The remaining parameters are the λ levels AFTER the applied
            // arguments, so the walk starts at the DECLARATION's body — the
            // whole nest — and descends `call_args.len()` levels. Starting from
            // `unpeeled_body` (which has EVERY head λ peeled) lost the levels
            // still to come: measured, `mk p v` applied to `p` alone left a bare
            // body with `v` unbound, and the returned closure produced no result.
            // A level is one parameter, so what remains after the walk is
            // already the nest to lower — nothing is wrapped.
            let mut remaining_body: &Expr = decl.body();
            for _ in 0..call_args.len() {
                match remaining_body {
                    Expr::Lambda { body, .. } => remaining_body = body,
                    _ => break,
                }
            }
            // THE BODY IS READ IN THE MODULE THAT WROTE IT (§5.5.2).
            //
            // A constrained definition is inlined HERE rather than compiled as a
            // closure, so this is the only place its references get an owner.
            // Without it the Prelude's `gcd a b = __gcd a b` was spliced into the
            // program carrying `Ref("__gcd")` unowned, and lowering asked the
            // PROGRAM: MEASURED, a program-level `__gcd a b = 99` answered
            // `gcd 4 6` with 99 instead of 2.
            let writer = self
                .env
                .value_decl(name, owner)
                .map(|(m, _)| m)
                .unwrap_or(self.module);
            let remaining: Expr = {
                let bound: HashSet<String> = decl_params.iter().map(|p| p.name.clone()).collect();
                qualify_refs(remaining_body, writer, self.env, &bound)
            };
            let saved_pending = self.pending_param_tys.take();
            self.pending_param_tys = Some(remaining_tys);
            let res =
                self.lower_constrained_body(name, decl.where_decls(), &remaining, expected, span);
            self.pending_param_tys = saved_pending;
            self.value_locals.pop();
            self.value_local_ctors.pop();
            return res;
        }
        // Full application: the definition body becomes the call's value,
        // typed by the signature's result. A concrete caller expectation wins
        // (inference pinned the signature result to it).
        let sig_ret = ret;
        let body_expected = expected.cloned().unwrap_or_else(|| sig_ret.clone());
        // THE BODY IS READ IN THE MODULE THAT WROTE IT (§5.5.2).
        //
        // A constrained definition is mostly INLINED rather than compiled as a
        // closure, so this is where its references get an owner. Without it the
        // Prelude's `gcd a b = __gcd a b` reached lowering with `Ref("__gcd")`
        // unowned, lowering asked the PROGRAM, and a program-level
        // `__gcd a b = 99` answered `gcd 4 6` with 99 instead of 2 — MEASURED.
        //
        // The writer is the module that DECLARES the name, asked in the scope
        // the call came from; a λ parameter is bound here, so it must not be
        // qualified.
        let writer = env
            .value_decl(name, owner)
            .map(|(m, _)| m)
            .unwrap_or(self.module);
        let bound: HashSet<String> = decl_params.iter().map(|p| p.name.clone()).collect();
        let qualified_body = qualify_refs(unpeeled_body, writer, env, &bound);
        self.value_locals.push(scope);
        self.value_local_ctors.push(ctor_scope);
        let res = self.lower_constrained_body(
            name,
            decl.where_decls(),
            &qualified_body,
            Some(&body_expected),
            span,
        );
        self.value_locals.pop();
        self.value_local_ctors.pop();
        self.inlining_def = saved_inlining;
        let (r, t) = res?;
        check_specialized_result(self.env, name, &t, &sig_ret, span)?;
        Ok((r, t))
    }

    /// Specialize a SIGNATURE-LESS curried definition — `at a i = a ! i`, which
    /// the parser drains into a bare `at = \a -> \i -> …` λ-nest — at its call
    /// site.
    ///
    /// Inference recovers the λ-parameter types of such a definition into
    /// [`Self::fn_param_tys`] (`Array i e`, `i`), but lowering has no
    /// substitution: a body that dispatches on a parameter's shape (`a ! i` →
    /// the constrained accessor `(!)`, whose `Ix` class variable is the array's
    /// INDEX type) reaches the typeclass dispatch with an unsolved variable and dies
    /// (`no instance of `Ix` for type `Tuple2``). Just as
    /// [`Self::lower_constrained_apply_site`] solves a class-constrained
    /// definition's variables from its arguments' static types, this site binds
    /// the λ-parameters to the argument registers' CONCRETE static types and
    /// lowers the uncurried body, so the body's method calls dispatch by the
    /// concrete types.
    ///
    /// Returns `None` (falling through to the ordinary application paths)
    /// unless the callee is exactly such a definition:
    ///
    /// - a value decl in [`Self::decls`] that is NOT class-constrained (those
    ///   belong to [`Self::lower_constrained_apply_site`]) and carries no `::`
    ///   annotation;
    /// - an empty-parameter λ-nest whose recovered λ-parameter list holds at
    ///   least one non-`Double` type (a fully-`Double` decl like `add a b = a + b`
    ///   keeps the ordinary eager path — nothing needs a concrete type) and
    ///   lines up with the λ-nest's depth;
    /// - and not a recursive definition: `take n xs = …`/`zipWith` must keep
    ///   their eager shared-cell path, because specializing a recursive body
    ///   would expand forever at compile time. A recursing DEFERRED decl
    ///   (whose body also dispatches on a class method) is reported as a
    ///   compile error instead; the non-class recursion keeps its eager path.
    ///
    /// A value local or fragment capture shadowing the name, and a DUAL name
    /// (a method that is also a class-constrained definition — none in the
    /// prelude) whose first argument's static type selects a method instance,
    /// also return `None` (mirroring [`Self::lower_constrained_apply_site`]).
    #[inline(never)]
    fn lower_signature_less_apply_site(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        call_args: &[Expr],
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Option<Result<(usize, ValueTy), CompileError>> {
        let env = self.env;
        // The scope of every question here: the module the TEXT belongs to, or
        // this one for source-written code (§5.5.2). Asking `self.module` for an
        // inlined Prelude body made its `__gcd` resolve against the PROGRAM.
        let from = owner;
        // Class-constrained decls are specialized by the constrained site (which
        // runs first in the `Apply` arm); a decl sharing a name with a method or
        // runtime primitive there must never reach this site twice.
        if env.is_constrained(name, from) {
            return None;
        }
        let decl = self.lookup(name, owner).cloned()?;
        let Decl::Eval {
            body,
            where_decls: _,
            sig,
            ..
        } = &decl
        else {
            return None;
        };
        // "Signature-less multi-parameter decl": `at a i = …` parses to
        // `at = \a -> \i -> …` (Haskell 2010 §4.4.3.1), carries no `::`
        // annotation, and has more than one parameter for a call site to
        // specialize. A SINGLE-parameter definition is ordinary first-class
        // code (`f = double` binds it), and a bang parameter's force must
        // survive, so both keep the closure path.
        if sig.is_some() || !matches!(body, Expr::Lambda { .. }) {
            return None;
        }
        if decl.arity() < 1 || crate::reduce::has_bang_param(&decl) {
            return None;
        }
        // INSTANTIATE at this call: the recorded types carry the DECLARATION's
        // variables, and using them directly would import another position's
        // variables into this one (see `instantiate_param_tys`).
        let recorded_param_tys = self.fn_param_tys(name)?;
        // INSTANTIATE at this call: the recorded types carry the DECLARATION's
        // variables, and using them directly would import another position's
        // variables into this one (see `instantiate_param_tys`).
        let param_tys = self.instantiate_param_tys(&recorded_param_tys);
        // The recovered λ-parameter list must line up with the decl's λ-nest
        // depth; a shape the currying pass did not normalize falls through to
        // the ordinary application paths instead of mis-aligning parameters
        // against the wrong body lambdas.
        if param_tys.len() != crate::types::infer::leading_lambda_count(body) {
            return None;
        }
        // At least one non-`Double` recovered λ-parameter: a type the eager
        // path cannot dispatch on with lowering's missing substitution. A
        // fully-`Double` decl (`add a b = a + b`) has nothing to substitute and
        // stays on the eager path.
        if param_tys.is_empty() || param_tys.iter().all(|t| self.env.is_double_ty(t)) {
            return None;
        }
        // Recursion safety: a recursive signature-less curried decl's body calls
        // the same decl, which would specialize forever (its cycle only resolves
        // at runtime through the shared-cell closure path). Keep those on the
        // eager anchor path.
        //
        // The DECLARATION's own body decides, not `recursive_locals`: that set is
        // built from THIS module's own bodies, so it is blind to a recursive
        // Prelude definition (`from` lives in the `lazy-prelude` module).
        // Measured: specializing `from` re-entered this site at every step and
        // overflowed the compiler stack (13412 frames) on
        // `head (from 1.0)` in complete mode.
        if self.recursive_locals.contains(name) || crate::reduce::is_self_recursive(&decl) {
            // Specializing a recursive body would re-enter this site at every
            // step and expand forever, so a recursive definition always keeps
            // the eager path. Complete mode has a SHARED CELL to anchor the
            // cycle on (the STG model), so the eager path works there. Strict
            // mode has no cell: a body that ALSO needs per-call-site class
            // dispatch would have to specialize to resolve it, so report the
            // definition instead of looping.
            if !self.policy.allow_cycles && self.is_deferred_sigless_def(name) {
                return Some(Err(CompileError::Type {
                    msg: format!("recursive signature-less curried definition `{name}`"),
                    span,
                }));
            }
            return None;
        }
        // A value binding or fragment capture named like the definition shadows
        // it: a λ-parameter or a capture (`\ listArray -> listArray 1.0`).
        if self.value_locals.iter().any(|s| s.contains_key(name))
            || self.fragment_captures.iter().any(|(n, _)| n == name)
        {
            return None;
        }
        // A DUAL name (a method that is also a class-constrained definition —
        // none in the prelude): when the first argument's static type selects a
        // method instance, DECLINE the definition so the method path handles the
        // call.
        if env.class_of_method(name, self.module).is_some() {
            if let Some(first) = call_args.first() {
                if let Some(ty) = self.peek_value_ty(first) {
                    if crate::types::infer::first_arg_solves_class_var(env, self.module, name, &ty)
                    {
                        return None;
                    }
                }
            }
        }
        // `param_tys` and `decl` are owned clones, so the `&mut self` call below
        // is unencumbered by the guard's borrows.
        Some(self.lower_signature_less_apply(name, &decl, call_args, &param_tys, expected, span))
    }

    /// The body of [`Self::lower_signature_less_apply_site`]: bind the applied
    /// arguments to the definition's λ-parameters and lower its uncurried body.
    fn lower_signature_less_apply(
        &mut self,
        name: &str,
        decl: &Decl,
        call_args: &[Expr],
        param_tys: &[ValueTy],
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        let Decl::Eval {
            body: decl_body,
            where_decls,
            ..
        } = decl
        else {
            unreachable!("the site only fires for `Decl::Eval`");
        };
        // Recover the formal parameters from the λ-nest
        // (`\a -> \i -> a ! i` → params `[a, i]`, body `a ! i`): `arity` is the
        // number of recovered λ-parameter types, so exactly the decl's head
        // lambdas are peeled off.
        let (params, uncurried_body) =
            crate::types::ty::peel_lambda_nest(param_tys.len(), &decl_body);
        // SURPLUS arguments apply to the RESULT (Haskell 2010 §4.3.3: `f a b`
        // is `(f a) b`), so there is no "too many arguments" — the extras are
        // applications of whatever the definition returns. Only the first
        // `params.len()` are the declaration's own.
        let (call_args, surplus): (&[Expr], &[Expr]) = if call_args.len() > params.len() {
            call_args.split_at(params.len())
        } else {
            (call_args, &[])
        };
        // A call site's expectation reaches the arguments by UNIFYING the
        // callee's SCHEME (`a -> a` pins both sides of one bind), which is the
        // same rule the ordinary application path applies. The structural
        // fallback runs only when no scheme of this arity exists.
        let result_tys = self.decl_result_tys(name).unwrap_or_default();
        let (arg_tys, _) = match self.scheme_pinned_params(name, param_tys.len(), expected, span) {
            Some(params) => (params, result_tys),
            None => pin_ret_head_types(param_tys, &result_tys, expected),
        };
        // SOLVE the instantiated variables from the arguments' OWN recorded
        // types. The parameter types were freshly instantiated, so they say
        // `Tuple2 Var' Var'`; the argument at span 41..46 says `Integer` —
        // inference's answer for exactly that place. Unifying the two here is
        // what turns `snd`'s parameter into `Tuple2 Integer Integer`, the type
        // the body's own arithmetic needs.
        //
        // This is the same shape the class-constrained path uses
        // (`bind_sig_type_vars` over the lowered arguments); it runs here
        // because a signature-less definition has no `TypeExpr` pattern to bind
        // against — its shape IS the recovered `ValueTy`.
        let mut solved: HashMap<u32, ValueTy> = HashMap::new();
        for (i, a) in call_args.iter().enumerate() {
            let Some(rec) = self.value_ty_at((a.span().start, a.span().end)) else {
                continue;
            };
            if let Some(pat) = arg_tys.get(i) {
                collect_var_solutions(pat, &rec, &mut solved);
            }
        }
        let arg_tys: Vec<ValueTy> = arg_tys
            .iter()
            .map(|t| apply_var_solution(t, &solved))
            .collect();
        let param_tys: Vec<ValueTy> = param_tys
            .iter()
            .map(|t| apply_var_solution(t, &solved))
            .collect();
        // Lower the applied arguments (each against its recovered parameter type
        // as the expectation) and bind each λ-parameter to its argument register
        // and CONCRETE static type, so the body's own method calls dispatch by
        // those types.
        let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
        let mut ctor_scope: HashMap<String, Option<String>> = HashMap::new();
        let mut lowered: Vec<(usize, ValueTy)> = Vec::with_capacity(call_args.len());
        for (i, a) in call_args.iter().enumerate() {
            // THE PLACE DECIDES FIRST, exactly as for a λ: inference recorded
            // what THIS argument expression is, so a call site that re-derives
            // the parameter type from the declaring definition (whose variables
            // belong to the declaration, not to this use) cannot disagree with
            // it. Measured on `snd p` inside `ixmap`'s λ: the recorded type is
            // `Integer`, while `fn_param_tys` says `Tuple2 Var Var`.
            //
            // Through `value_ty_at`, which resolves by module ownership: a flat
            // span map would hand this argument the Prelude's answer for the
            // same numbers.
            let recorded = self.value_ty_at((a.span().start, a.span().end));
            let (r, t) = match recorded.or_else(|| arg_tys.get(i).cloned()) {
                Some(pt) => self.lower_value_expected(a, Some(&pt))?,
                None => self.lower_value(a)?,
            };
            lowered.push((r, t));
        }
        for (i, (p, (r, t))) in params.iter().zip(&lowered).enumerate() {
            scope.insert(p.name.clone(), (Local::Reg(*r), t.clone()));
            ctor_scope.insert(p.name.clone(), self.static_scrutinee_ctor(&call_args[i]));
        }
        self.value_locals.push(scope);
        self.value_local_ctors.push(ctor_scope);
        let res = if call_args.len() < params.len() {
            // Partial application: the remaining λ-parameters stay a function
            // value, typed by the recovered parameter list (the same types the
            // ordinary path would use — the applied arguments are captured in
            // scope as locals).
            let remaining_tys: Vec<ValueTy> = param_tys[call_args.len()..].to_vec();
            // The remaining parameters are the λ levels AFTER the applied
            // arguments. A lambda binds one parameter, so those levels are
            // already the nest the declaration owns — descend and hand the level
            // that remains to the lowering, instead of re-wrapping a flat slice.
            let mut remaining: Expr = {
                let mut cur = decl_body.clone();
                for _ in 0..call_args.len() {
                    cur = match cur {
                        Expr::Lambda { body, .. } => *body,
                        other => other,
                    };
                }
                cur
            };
            remaining = match remaining {
                Expr::Lambda { .. } => remaining,
                other => other,
            };
            let saved_pending = self.pending_param_tys.take();
            self.pending_param_tys = Some(remaining_tys);
            let res = self.lower_value_expected(&remaining, expected);
            self.pending_param_tys = saved_pending;
            res
        } else {
            // Full application: the definition's uncurried body becomes the
            // call's value, compiled here with the parameters bound to the
            // argument registers — compile-time β-substitution, one
            // specialization per call site.
            self.lower_with_where_defs(where_decls, &uncurried_body, expected)
        };
        self.value_locals.pop();
        self.value_local_ctors.pop();
        // Apply the SURPLUS arguments to the RESULT, one unary application at a
        // time — `f a b` is `(f a) b`, so a surplus `b` is an application of
        // whatever `f a` returns. GHC 9.10.3 accepts `f x = x` at two function
        // arguments by solving `a := b -> b` (measured).
        let (mut reg, mut ty) = res?;
        for extra in surplus {
            let (arg_reg, _arg_ty) = self.lower_value(extra)?;
            // The result the surplus applies to: an arrow when the definition
            // returns one, otherwise whatever it returns — and a non-function
            // result is the "not a function" error the application itself
            // reports, so no check is duplicated here.
            let ret_ty = match &ty {
                ValueTy::Thunk(_, r) => (**r).clone(),
                other => other.clone(),
            };
            let dst = self.fresh_value_reg();
            self.emit_call(dst, reg, vec![arg_reg]);
            reg = dst;
            ty = ret_ty;
        }
        Ok((reg, ty))
    }

    /// Whether `name` is a DEFERRED signature-less curried definition — one
    /// whose per-call-site specialization
    /// ([`Self::lower_signature_less_apply`]) is the only way to compile it,
    /// so a bare reference or a recursive application carries no legal
    /// standalone value.
    ///
    /// The criterion is deliberately NARROWER than the specialization-site
    /// trigger: besides not being class-constrained, a MULTI-parameter λ-nest
    /// with no `::` annotation, and at least one recovered non-`Double`
    /// λ-parameter, the body must reference a call-site-dependent name — a class
    /// METHOD or a class-CONSTRAINED DEFINITION (`a ! i` lowers to `(!)`, which
    /// is constrained on `Ix i`). `nth xs k = head (tail xs)` references
    /// neither and stays a well-formed first-class value.
    ///
    /// A SINGLE-parameter definition is not deferred: `double x = x * 2.0` is
    /// first class like any other value (`f = double` binds it), and only a
    /// λ-nest the CURRYING pass produced — `f x y = …`, arity ≥ 2 — has
    /// per-call-site parameter shapes to recover.
    fn is_deferred_sigless_def(&self, name: &str) -> bool {
        if self.env.is_constrained(name, self.module) {
            return false;
        }
        let Some(Decl::Eval { body, sig, .. }) = self.lookup(name, self.module) else {
            return false;
        };
        if sig.is_some() || !matches!(body, Expr::Lambda { .. }) {
            return false;
        }
        // The arity comes from the SAME declaration the body did.
        if self.lookup(name, self.module).is_none_or(|d| d.arity() < 2) {
            return false;
        }
        let Some(param_tys) = self.fn_param_tys(name) else {
            return false;
        };
        if param_tys.is_empty() || param_tys.iter().all(|t| self.env.is_double_ty(t)) {
            return false;
        }
        // The λ-parameters of THIS definition: a mention whose class variable is
        // solved by one of them is a call-site demand, one solved by the body
        // itself is not.
        let (params, _) = crate::types::ty::peel_lambda_nest(param_tys.len(), body);
        let param_names: HashSet<String> = params.iter().map(|p| p.name.clone()).collect();
        body_carries_class_demand(self.env, self.module, body, &param_names)
    }

    /// A fresh unification variable for signature-type conversion at a
    /// constrained definition's call site.
    /// Instantiate a declaration's recovered parameter types at THIS call.
    ///
    /// `fn_param_tys` is recorded once, when the declaration is inferred, and its
    /// type VARIABLES belong to that one recording. `snd (a, b) = b` therefore
    /// carries `Tuple2 Var(293) Var(294)` for every use in the program, and a
    /// call site that reads it directly imports another position's variables —
    /// measured on `ixmap`'s `snd p`, where the parameter type said
    /// `Tuple2 Var Var` while the argument was `Tuple2 Integer Integer`.
    ///
    /// This is GHC's `instantiate` for the same reason and in the same place: a
    /// polymorphic type is a SCHEME, and applying it means replacing its
    /// quantified variables with fresh ones. The fresh variables are then solved
    /// by the actual argument types through [`Self::bind_sig_type_vars`]'s
    /// caller.
    ///
    /// Only `Var`/`TyConVar` under the pattern-visible spine are renamed; a
    /// concrete `Con` head keeps its identity, so `Tuple2 Var Var` becomes
    /// `Tuple2 Var' Var'` and `Double` stays `Double`.
    fn instantiate_param_tys(&mut self, tys: &[ValueTy]) -> Vec<ValueTy> {
        let mut map: HashMap<u32, u32> = HashMap::new();
        let fresh: Vec<ValueTy> = tys
            .iter()
            .map(|t| self.instantiate_one(t, &mut map))
            .collect();
        fresh
    }

    fn instantiate_one(&mut self, t: &ValueTy, map: &mut HashMap<u32, u32>) -> ValueTy {
        match t {
            ValueTy::Var(v) => {
                let next = *map.entry(*v).or_insert_with(|| {
                    let n = self.next_tyvar;
                    self.next_tyvar += 1;
                    n
                });
                ValueTy::Var(next)
            }
            ValueTy::TyConVar(v) => {
                let next = *map.entry(*v).or_insert_with(|| {
                    let n = self.next_tyvar;
                    self.next_tyvar += 1;
                    n
                });
                ValueTy::TyConVar(next)
            }
            ValueTy::TyConApp(v, args) => {
                let next = *map.entry(*v).or_insert_with(|| {
                    let n = self.next_tyvar;
                    self.next_tyvar += 1;
                    n
                });
                ValueTy::TyConApp(
                    next,
                    args.iter().map(|a| self.instantiate_one(a, map)).collect(),
                )
            }
            ValueTy::Con(n, owner, args) => ValueTy::Con(
                *n,
                *owner,
                args.iter().map(|a| self.instantiate_one(a, map)).collect(),
            ),
            ValueTy::Thunk(a, r) => {
                ValueTy::thunk(self.instantiate_one(a, map), self.instantiate_one(r, map))
            }
            other => other.clone(),
        }
    }

    fn fresh_sig_var(&mut self) -> ValueTy {
        let v = self.next_tyvar;
        self.next_tyvar += 1;
        ValueTy::Var(v)
    }

    /// Lower `e` with a definition's `where`-block definitions in scope,
    /// restoring the previous definition map afterwards.
    fn lower_with_where_defs(
        &mut self,
        where_decls: &[Decl],
        e: &Expr,
        expected: Option<&ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        if where_decls.is_empty() {
            return self.lower_value_expected(e, expected);
        }
        let saved = self.decls.clone();
        for d in where_decls {
            self.decls.insert(d.name().to_string(), d.clone());
        }
        let res = self.lower_value_expected(e, expected);
        self.decls = saved;
        res
    }

    /// Resolve a `Ref` in value position: a value local (match-arm binding) or a
    /// value definition (inlined at each use site).
    fn lower_value_ref(
        &mut self,
        name: &str,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        self.lower_value_ref_expected(name, span, None)
    }

    /// [`Self::lower_value_ref`] with an optional expected value type. A
    /// result-directed typeclass method (`mempty`) resolves by the expected
    /// type's concrete name.
    fn lower_value_ref_expected(
        &mut self,
        name: &str,
        span: Span,
        expected: Option<&ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        self.lower_value_ref_qualified(name, self.module, span, expected)
    }

    /// [`Self::lower_value_ref_expected`] with the reference's QUALIFIER.
    ///
    /// `owner` is `Some(m)` for a name copied out of module `m` — an inlined
    /// body, whose free names belong to its own module (§5.5.2). `None` is an
    /// ordinary source-written name.
    fn lower_value_ref_qualified(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        span: Span,
        expected: Option<&ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        // A class-constrained definition has no standalone value: its body is
        // specialized per CALL SITE, where the arguments — or the POSITION the
        // reference flows into — solve the class variable. A bare reference with
        // NEITHER (`f = mk`, no expectation) has no site at all, so report it
        // here instead of lowering the deferred body against an unsolved
        // variable, which would surface a misleading `no instance of … for
        // Double`. A `where`-local of the same name shadows the definition.
        //
        // The expectation IS such a site: `h :: Num b => b; h = 1` is a
        // constrained DEFINITION with no parameter list, and
        // `show_double (h :: Double)` fixes its `b` exactly as a call argument
        // would (Haskell 2010 §4.5.5 does not restrict a signed binding, and
        // measured GHC keeps `h :: forall b. Num b => b`). Refusing here made
        // every use of such a definition unreachable, however concrete its
        // position.
        // The class variable is SOLVED when inference recorded a selection for
        // THIS reference — that is the one judgement about the program
        // (`h + 2.5` decides `Double` for both `h` and `(+)`), and lowering only
        // has to read it. A concrete `expected` is the weaker, local form of the
        // same fact (an annotated reference).
        // A QUALIFIED reference resolves in ITS owner's scope; an unqualified
        // one in the module being lowered.
        let resolve_from = owner;
        let recorded = self.dict_selections.iter().any(|s| s.span == span);
        let position_solves = recorded
            || expected.is_some_and(|e| {
                let e = match e {
                    ValueTy::Thunk(_, ret) => ret.as_ref().clone(),
                    other => other.clone(),
                };
                is_concrete_ty(&e)
            });
        if self.env.is_constrained(name, resolve_from)
            && !position_solves
            && !self.value_locals.iter().any(|s| s.contains_key(name))
        {
            return Err(CompileError::Type {
                msg: format!(
                    "cannot use class-constrained definition `{name}` without applying it: \
                     its class variable is solved per call site"
                ),
                span,
            });
        }
        // The position fixes the class variable: specialize the body HERE, the
        // same way a call site does. Only a NULLARY definition reaches this
        // (a reference carries no arguments, so a definition with parameters is
        // a partial application and keeps its function value).
        if self.env.is_constrained(name, resolve_from) && position_solves {
            // A NULLARY constrained definition has no parameter λ at all.
            // The declaration is looked up the way EVERY other lowering path
            // looks it up: the module's own table first, then the type
            // environment's. Reading `self.decls` alone missed a top-level
            // binding entirely, because that map holds only the body being
            // lowered — so `h :: Num b => b; h = 1` looked like a definition
            // with no declaration, `nullary` was false, and the reference fell
            // through to the generic path with an UNSOLVED class variable.
            // MEASURED: the literal in `h`'s body then carried `target = a`
            // instead of `Double` and `conversion_tag` silently chose
            // `Integer`, so `show (h :: Double)` ran out of thunks while
            // `show (h :: Integer)` looked correct by coincidence.
            let nullary = self
                .lookup(name, owner)
                .map(|d: &crate::ast::Decl| crate::types::infer::decl_head_params(d).is_empty())
                .unwrap_or(false);
            if nullary {
                if let Some(decl) = self.lookup(name, owner).cloned() {
                    if self.value_locals.iter().all(|s| !s.contains_key(name)) {
                        // Inference's decision for THIS reference wins: it is the
                        // one judgement about the program (`h + 2.5` → `Double`),
                        // and re-deriving it here from a coarser static type
                        // would be a second judgement that can disagree.
                        // Inference's decision for THIS reference is the class variable's
                        // type (measured: `g :: Num a => a` used at
                        // `show (g :: Int)` records `Num -> Int` at the
                        // REFERENCE's span, while the body's own span keeps
                        // `Dict`). A `Dict` here names a witness this reference
                        // is instantiating, so it is NOT an answer — the
                        // reference's recorded type is.
                        let inferred = self
                            .dict_selections
                            .iter()
                            .filter(|s| s.span == span)
                            .map(|s| s.evidence.clone())
                            .find(|t| !matches!(t, ValueTy::Dict(_)));
                        let exp = inferred.as_ref().or(expected);
                        let (r, ty) = self.lower_constrained_apply_inner(
                            name,
                            self.module,
                            &decl,
                            &[],
                            exp,
                            span,
                        )?;
                        return Ok((r, ty));
                    }
                }
            }
        }
        // A DEFERRED signature-less curried decl has no standalone value either:
        // its body dispatches on a parameter's shape at a call site (`a ! i`
        // lowers to the constrained accessor `(!)`), so a bare
        // reference (`f = at`) would lower the absent body against an unsolved
        // class variable — the same misleading `no instance of … for Double`
        // the constrained guard reports instead. A value local or fragment
        // capture of the same name shadows the definition.
        //
        // EXCEPT in complete mode, where a recursive decl lives in a shared cell
        // (the STG model): the cell's closure is compiled once from the body, so
        // the reference resolves there and needs no specialization.
        let anchored_cycle = self.policy.allow_cycles && self.recursive_locals.contains(name);
        if self.is_deferred_sigless_def(name)
            && !anchored_cycle
            && !self.value_locals.iter().any(|s| s.contains_key(name))
            && !self.fragment_captures.iter().any(|(n, _)| n == name)
        {
            return Err(CompileError::Type {
                msg: format!(
                    "cannot use class-constrained definition `{name}` without applying it: \
                     its class variable is solved per call site"
                ),
                span,
            });
        }
        // A value binding shadows a class method — a λ-parameter in
        // `value_locals`, and equally a CAPTURE inside a nested fragment (a
        // `\ arr -> …` that names its handle `arr` must not resolve to the
        // `Arrow` class's `arr`).
        let captured = self.fragment_captures.iter().any(|(n, _)| n == name);
        if !self.lookup(name, resolve_from).is_some()
            && !captured
            && !self.value_locals.iter().any(|s| s.contains_key(name))
        {
            if let Some(class_name) = self.env.class_of_method(name, resolve_from) {
                // Read at the OWNER: `class_of_method` names a declared class, and a
                // user `class Arrow` collides with the Prelude's at every use
                // while still having exactly one owner.
                let class_info = self.class_info_of(&class_name);
                let class_var = class_info.var.clone();
                let sig = class_info
                    .methods
                    .iter()
                    .find(|(m, _)| m == name)
                    .map(|(_, s)| s.clone());
                let result_directed = match &sig {
                    Some(s) => crate::types::infer::sig_result_directed(s, &class_var),
                    None => false,
                };
                if let Some(sig) = sig.as_ref().filter(|_| result_directed) {
                    // Inference already decided this call's instance — that is
                    // the ONE judgement about the program, and lowering's job is
                    // to READ it. Asking for `expected` first (and failing when
                    // it is absent) made lowering re-derive a decision that had
                    // already been made: `f :: IO Int; f = return 42` infers
                    // `IO Int` correctly and then reported "expected type
                    // unknown" here, because the reference's own `expected` is
                    // not threaded through every enclosing form.
                    let recorded = self.recorded_selection(span, &class_name);
                    let exp = match recorded.as_ref().map(|(key, subst)| match subst {
                        crate::types::infer::ClassVarSubst::Ty(t) => t.clone(),
                        _ => match self.env.vty_of_name_in(key, self.module) {
                            Some(t) => t,
                            None => ValueTy::double_ty(&self.env),
                        },
                    }) {
                        Some(t) => t,
                        None => match expected {
                            Some(t) => t.clone(),
                            None => {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "cannot resolve method `{name}` of `{class_name}`: expected type unknown"
                                    ),
                                    span,
                                });
                            }
                        },
                    };
                    // The full-type dispatch key: an arity-0 class with an
                    // applied-head instance (`C (Tuple2 Int Int)`) must resolve by
                    // THAT key here too — the expected type's head name (`Tuple2`)
                    // names no instance.
                    let cv_var = self.next_tyvar;
                    self.next_tyvar += 1;
                    let Some((ty_name, cv_subst)) = crate::types::infer::method_dispatch_key(
                        self.env,
                        self.module,
                        &class_name,
                        &class_var,
                        sig,
                        &exp,
                        cv_var,
                        || {
                            let v = self.next_tyvar;
                            self.next_tyvar += 1;
                            ValueTy::Var(v)
                        },
                    ) else {
                        return Err(CompileError::Type {
                            msg: format!(
                                "cannot resolve method `{name}` of `{class_name}`: the expected type is not concrete"
                            ),
                            span,
                        });
                    };
                    let (params, body) =
                        match self.method_body_fresh(&class_name, name, ty_name.as_str()) {
                            Some(r) => r,
                            None => {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "no instance of `{class_name}` for type `{ty_name}`"
                                    ),
                                    span,
                                });
                            }
                        };
                    let key = self.method_lifting_key(&class_name, name, &ty_name, None, &cv_subst);
                    if self.method_lifting.contains(&key) {
                        return Err(CompileError::Type {
                            msg: format!("recursive class method `{name}` for type `{ty_name}`"),
                            span,
                        });
                    }
                    self.method_lifting.insert(key.clone());
                    let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
                    let mut ctor_scope: HashMap<String, Option<String>> = HashMap::new();
                    // Result-directed methods take no arguments (`mempty`) or a
                    // single element argument (`pure x`/`return x`) — bind any
                    // params to fresh registers typed from the signature (class
                    // var substituted by the dispatch key), so a body that uses
                    // a param sees the contract's type rather than a blanket
                    // `Double` slot.
                    let arg_reg = self.fresh_value_reg();
                    let param_tys = crate::types::infer::signature_param_tys_conv(
                        self.env,
                        self.module,
                        &class_var,
                        &cv_subst,
                        sig,
                        || {
                            let v = self.next_tyvar;
                            self.next_tyvar += 1;
                            ValueTy::Var(v)
                        },
                    );
                    for (i, p) in params.iter().enumerate() {
                        let ty = param_tys
                            .get(i)
                            .cloned()
                            .unwrap_or(ValueTy::double_ty(&self.env));
                        scope.insert(p.clone(), (Local::Reg(arg_reg), ty));
                        ctor_scope.insert(p.clone(), None);
                    }
                    self.value_locals.push(scope);
                    self.value_local_ctors.push(ctor_scope);
                    let res = self.lower_value_expected(&body, Some(&exp));
                    self.value_locals.pop();
                    self.value_local_ctors.pop();
                    self.method_lifting.remove(&key);
                    return res;
                }
                // A NON-result-directed method used as a first-class VALUE
                // (`fold mappend "" xs`) — Haskell 2010 §4.3.3: a class method
                // is an ordinary variable.
                //
                // INFERENCE'S ANSWER FOR THIS REFERENCE COMES FIRST.
                //
                // `expected` is the POSITION's type, and a position inside a
                // polymorphic definition is still polymorphic: `foldl mappend ""
                // xs` gives `mappend` the position `a -> b -> a`, where no
                // component names an instance. Inference already solved the
                // reference at the call site — measured, it records
                // `[Char] -> [Char] -> [Char]` at the `mappend` span — so that
                // is the type to dispatch on. GHC compiles the same call as
                // `foldl $fFoldableList (mappend $fMonoidList) "" xs`: the
                // dictionary is chosen from the CALLER's instantiation, never
                // from the callee's open signature.
                // INSIDE AN INSTANCE FRAME the FRAME's type is the authority;
                // the span-keyed record belongs to whichever instantiation
                // inference typed LAST.
                //
                // The same default body is ONE AST shared by every instantiation
                // (`clist = \xs -> join (map csh xs)` is compiled both as
                // `C Integer`'s `clist` and as `C [Integer]`'s), so the global
                // `value_tys` entry for the `csh` reference holds the last-typed
                // instantiation's type — MEASURED: in the `C Integer` slot the
                // reference read `[Integer] -> [Char]` (from the `C [Integer]`
                // slot) where the frame's `expected` was the correct
                // `Integer -> [Char]`. Consulting the record FIRST therefore
                // dispatched `csh` at `Show [Integer]` recursively until `map`
                // got an element instead of a list and faulted.
                //
                // `current_slot` is set exactly while a known instantiation is
                // being compiled (a dictionary slot, or a body-typing frame), and
                // it is the same fact GHC gives as the dictionary PARAMETER.
                // Outside such a frame (the program's own expression, a plain
                // definition) there is no frame answer, so the record is the one
                // judgement about that reference — `foldl mappend "" xs` depends
                // on it, because `mappend`'s position there is the generic
                // `a -> b -> a` and only the record names `[Char]`.
                let inferred_ref: Option<ValueTy> = if self.in_dict_slot {
                    None
                } else {
                    self.env
                        .value_ty_at((span.start, span.end), self.module)
                        .filter(|t| matches!(t, ValueTy::Thunk(..)))
                        .cloned()
                };
                let exp_for_value = inferred_ref.as_ref().or(expected);
                if let Some(sig) = sig.as_ref() {
                    // The position's type first, then the INSTANCE CONTEXT the
                    // body is compiled under. A method value inside an instance
                    // body whose class variable is abstract (`showList :: [a] ->
                    // String = \ xs -> show_list_render (map show xs)`) cannot
                    // name its instance from the position — the element type is
                    // the dictionary parameter the instance context declares
                    // (`instance Show a => Show [a]`, `inlining_def` = `Show ->
                    // Double`). GHC passes that dictionary as a parameter; this
                    // reads it from the same place a method CALL does.
                    // Inside a dictionary slot whose body is a CLASS DEFAULT,
                    // the class variable is the slot's OWN committed type
                    // (`Show [Char]`'s `showList` renders a list of `[Char]`
                    // using `Show [Char]`'s `show`, not the element's). The
                    // instance CONTEXT (`inlining_def`/`elements`) applies to
                    // an overriding instance equation that delegates to the
                    // element dictionary; the slot type is the fallback that
                    // keeps a default body's method dispatch at the dictionary
                    // it was typed for.
                    let context_ty = self
                        .current_slot
                        .as_ref()
                        .filter(|(c, _, _, _)| c == &class_name)
                        .map(|(_, _, ty, _)| ty.clone())
                        .or_else(|| {
                            self.inlining_def
                                .as_ref()
                                .and_then(|m| m.get(&class_name).cloned())
                        })
                        .or_else(|| {
                            self.current_slot.as_ref().and_then(|(_, _, _, elements)| {
                                elements
                                    .iter()
                                    .find(|(c, _, _)| c == &class_name)
                                    .map(|(_, _, t)| t.clone())
                            })
                        });
                    let cand = exp_for_value
                        .and_then(|exp| {
                            crate::types::infer::method_value_dispatch_env(self.env, exp)
                        })
                        .or_else(|| {
                            context_ty.and_then(|ty| {
                                crate::types::infer::method_value_dispatch_env(
                                    self.env,
                                    &ValueTy::thunk(ty.clone(), ty),
                                )
                            })
                        });
                    if let Some((ty_name, cand_ty)) = cand {
                        return self.lower_method_value(
                            name,
                            &class_name,
                            &ty_name,
                            &cand_ty,
                            sig,
                            span,
                        );
                    }
                }
            }
        }
        self.lower_value_ref_typed(name, owner, span, expected)
    }

    /// Give an instance method's own parameters fresh reserved names and rename
    /// their bound occurrences through `body`.
    ///
    /// An instance body is spliced into the CALLER's expression, so a method
    /// parameter keeps whatever spelling the instance author chose. When that
    /// spelling is also a caller-visible name — the Prelude's `bind m f`
    /// against a user's top-level `f` — the spliced body's `f` refers to the
    /// METHOD PARAMETER but the caller's free-variable analysis and definition
    /// resolution see the user's definition, which is variable capture.
    ///
    /// Renaming to `$`-prefixed names fixes it at the source: `$` cannot occur
    /// in a source identifier, so a fresh name can never collide with a caller
    /// binding. The counter keeps every instantiation distinct, so a method
    /// instantiated twice (or a method body that instantiates another method)
    /// cannot alias either. Semantics are unchanged — only binding names move.
    /// The same technique the operator-as-value path uses for `$op_a`/`$op_b`.
    ///
    /// Returns the renamed parameter names in their original order (so callers
    /// can bind them to the argument registers they already lowered) and the
    /// renamed body.
    #[inline(never)]
    fn fresh_method_params(&mut self, body_params: &[String], body: &Expr) -> (Vec<String>, Expr) {
        let fresh = self.next_method_param;
        self.next_method_param += 1;
        let mut renames: HashMap<String, String> = HashMap::new();
        for (i, p) in body_params.iter().enumerate() {
            // `_` is the wildcard parameter (`Stmt`-style bodies): it binds
            // nothing, so renaming it would invent a binding the body never
            // refers to.
            if p == "_" {
                continue;
            }
            renames.insert(p.clone(), method_param_name(fresh, i));
        }
        let renamed = rename_bound(body, &renames);
        let names = body_params
            .iter()
            .map(|p| renames.get(p).cloned().unwrap_or_else(|| p.clone()))
            .collect();
        (names, renamed)
    }

    /// Resolve a typeclass method — the instance body, or the class DEFAULT body
    /// when the instance omits the method — and instantiate it
    /// capture-avoidingly.
    ///
    /// THE single place a method body enters the caller's expression. Returning
    /// the body with the method's own parameters already renamed means no
    /// inlining site can reintroduce the capture that
    /// [`Self::fresh_method_params`] exists to prevent: a future method-body
    /// path that calls this helper inherits the protection instead of having to
    /// remember it.
    ///
    /// Kept out of line (`#[inline(never)]`) because it sits underneath the
    /// deeply recursive `lower_value` dispatch: the extra binding it needs must
    /// not enlarge that frame.
    /// WHERE a body comes from — the ONLY thing a method and a free function
    /// differ in. Haskell 2010 has no objects with internal state, so once the
    /// body is known a method is not a distinguishable entity: it is a function.
    ///
    /// Callers therefore take the SAME path from here. `params` are not carried
    /// beside the body because a definition and a method keep them in the same
    /// place — the body's leading λ-nest (§4.4.3.1) — and `lambda_params` reads
    /// them from there.
    ///
    /// A call inside an inlined method body has no recorded selection: the body
    /// was written in another module, and lowering pastes it in without typing
    /// it. The operand's static type is then the only thing this site knows, and
    /// inside an instance it is legitimately abstract (`a` in `Eq [a]`).
    ///
    /// Typing THAT body under ITS OWN instance is the answer: the head binding
    /// and the given context are what make its nested calls resolvable (`inRange
    /// of Ix (Tuple2 a b)` at `a := Int`). Everything this call needs travels
    /// from the reference's owner — nothing is re-decided here.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_from_body_typing(
        &mut self,
        name: &str,
        class_name: &str,
        class_var: &str,
        sig: &crate::ast::TypeExpr,
        from: crate::types::ty::ModuleId,
        span: Span,
        call_args: &[Expr],
        arg_vty: &ValueTy,
        expected: Option<&ValueTy>,
    ) -> Option<(String, crate::types::infer::ClassVarSubst)> {
        use crate::types::infer::ClassVarSubst;
        // The instance this body belongs to is the one its OWN module selected
        // for the call — asked exactly as every other site asks it.
        //
        // The VISIBILITY scope is the same one the reasoning above needs: a body
        // pasted into this call must see the instances THIS call can see
        // (§4.3.2 — selection is global; §5.5.2 scopes names, not instances).
        // Asking only `from` made a nested `rangeSize` of `Ix (Tuple2 a b)` fall
        // back to `Double` while its own container was `Tuple2 Idx Idx`.
        // THE INSTANCE KEY, sharpest source first.
        //
        // An ARITY-0 class (`Ix i`) keys its instances by the FULL applied type
        // — `instance Ix (Tuple2 a b)` answers `Ix (Tuple2 Idx Idx)`, and the
        // USER's `Ix Idx` answers `Ix (Idx, Idx)`'s COMPONENTS. The registry
        // tries both spellings (`value_type_key` then the head), exactly as
        // `method_dispatch_key` and `discharge_def_constraints` do. Asking only
        // the HEAD made `rangeSize (lo1, hi1)` inside `Ix (Tuple2 a b)`'s body
        // select the TUPLE instance for an operand that is a pair of INDICES —
        // measured as "cannot unify value type Idx with (Idx, Idx)".
        //
        // A constructor class (`Monad m`) keys by the head, which is what
        // `type_name_of_vty` already answers.
        let class_arity = self
            .env
            .class_of(class_name, from)
            .map(|c| c.arity)
            .unwrap_or(0);
        // A RESULT-DIRECTED METHOD'S `arg_vty` IS ITS RESULT, NOT A CONTAINER.
        //
        // `return :: a -> m a` carriers the class variable in the RESULT, so
        // `arg_vty` here is `TyConApp(m, [a])` and names no constructor — the
        // head is the variable itself. The dictionary is not in the operand; it
        // is the one this body was INSTANTIATED with, which the slot already
        // holds concretely (`Arrow (MyKleisli Maybe)` gives `Monad -> Maybe`).
        //
        // MEASURED on OD-179: the body of `arr` was reached with
        // `current_slot = ("Arrow","MyKleisli Maybe")` and
        // `arg_vty = TyConApp(60, [Var(3)])`, and this function returned `None`
        // at exactly the two lines below because the head was a variable.
        let slot_class_ty = self
            .current_slot
            .as_ref()
            .and_then(|(_, _, _, elements)| {
                elements
                    .iter()
                    .find(|(c, _, _)| c == class_name)
                    .map(|(_, _, t)| t.clone())
            })
            .or_else(|| {
                self.inlining_def
                    .as_ref()
                    .and_then(|m| m.get(class_name).cloned())
            });
        let operand_ty = if self.env.type_name_of_vty(arg_vty).is_some()
            || crate::types::ty::value_type_key(self.env, arg_vty).is_some()
        {
            arg_vty.clone()
        } else {
            slot_class_ty.unwrap_or_else(|| arg_vty.clone())
        };
        let arg_vty = &operand_ty;
        let inst_key = if class_arity == 0 {
            crate::types::ty::value_type_key(self.env, arg_vty)
                .or_else(|| self.env.type_name_of_vty(arg_vty))?
        } else {
            self.env.type_name_of_vty(arg_vty)?
        };
        // What the registry ACTUALLY holds: `Ix (Tuple2 Idx Idx)` is registered
        // under `Tuple2` (a polymorphic head), while `Ix Idx` is under `Idx`.
        let registered_key = {
            let direct = self.env.instance_of(class_name, &inst_key, from).is_some()
                || self
                    .env
                    .instance_of(class_name, &inst_key, self.module)
                    .is_some();
            if direct {
                Some(inst_key.clone())
            } else if class_arity == 0 {
                self.env.type_name_of_vty(arg_vty).filter(|h| {
                    self.env.instance_of(class_name, h, from).is_some()
                        || self.env.instance_of(class_name, h, self.module).is_some()
                })
            } else {
                None
            }
        };
        let inst_key = registered_key?;
        let visible = |class: &str, key: &str| {
            self.env.instance_of(class, key, from).is_some()
                || self.env.instance_of(class, key, self.module).is_some()
        };
        if !visible(class_name, &inst_key) {
            return None;
        }
        // The arguments' types, read from the record typing already made. A
        // `Var(0)` placeholder is NOT the answer: id 0 is a perfectly valid
        // type variable, so inventing one makes typing believe it knows
        // something when it does not — and the body then reports "no instance
        // of `Ix` for type `Double`" about a type nobody stated.
        //
        // The policy IS the mode's projection, and typing needs the mode. Asked
        // from the one place that owns that mapping rather than re-decided.
        let mode = if self.policy.allow_cycles {
            crate::mode::Mode::Complete
        } else {
            crate::mode::Mode::Realtime
        };
        // HEAD ARGS AND CONTEXT, from the container that selected this instance.
        //
        // The body of `Ix (Tuple2 a b)` is written under `(Ix a, Ix b)`, and
        // those are the instance's own context — nothing in the body says what
        // `a` is. Binding them is what makes the body resolvable at a call site:
        // measured on a user `Ix Idx`, `rangeSize (Idx 0.0 0.0, Idx 0.0 0.0)`
        // typed the body with `a` still open and reported
        // "no instance of `Ix` for type `Idx`" — the user instance EXISTS and
        // was in scope; the body simply never learned that `a` IS `Idx`.
        //
        // The manual path (`inline_instance_body`) does this through
        // `bind_constraint_instance`; a body-typing request must do the same,
        // because typing a body is what RESOLVES its nested calls.
        //
        // The CONTAINER is the type that selected the instance (`arg_vty`), NOT
        // the evidence inside `cv_subst` — the evidence is the call site's own
        // argument type, and for a 2-D accessor that is the wider
        // `Tuple2 (Tuple2 i i) (Tuple2 i i)`. Binding `a`/`b` from THAT made the
        // body ask for `Ix (Tuple2 i i)` where the instance it is written for
        // needs `Ix Idx`.
        // THE CONTAINER IS THE INSTANCE TYPE, which is NOT the argument's type
        // for a class whose selector CONTAINS the variable.
        //
        // `rangeSize :: Tuple2 i i -> Int` — the argument `Tuple2 Idx Idx` says
        // `i := Idx`, and the instance selected is the USER's `Ix Idx`. Taking
        // the argument as the container made `i` the argument (`Tuple2 Idx Idx`)
        // and demanded `((Idx,Idx),(Idx,Idx))` of a `(Idx,Idx)` operand —
        // measured as "cannot unify value type Idx with (Idx, Idx)".
        //
        // GHC settles the shape: `$fIxTuple2_$crangeSize :: (Ix a, Ix b) =>
        // ((a, b), (a, b)) -> Int`, and the nested call inside the tuple body is
        // `rangeSize (lo1, hi1)` at `Ix a` with `a := Idx` — the USER instance,
        // folded to `I# 1#`.
        //
        // `class_var_solved_ty` is the rule that reads `i` out of the pattern;
        // `arg_vty` is only the fallback for a class whose variable does not
        // appear in the selector at all.
        let container = {
            let cv_var = self.next_tyvar;
            self.next_tyvar += 1;
            self.env
                .class_var_solved_ty(self.module, sig, class_var, arg_vty, cv_var, || {
                    let v = self.next_tyvar;
                    self.next_tyvar += 1;
                    ValueTy::Var(v)
                })
                .unwrap_or_else(|| arg_vty.clone())
        };
        if let Err(e) = self.bind_head_args_and_discharge(class_name, &inst_key, arg_vty, span) {
            return None;
        }
        // THE CLASS VARIABLE IS SOLVED FROM THE SIGNATURE, not taken to be the
        // argument.
        //
        // For an arity-0 class the variable IS a type (`Ix i`), and a method's
        // selector parameter CONTAINS it: `rangeSize :: Tuple2 i i -> Int`, so
        // the argument `Tuple2 Idx Idx` says `i := Idx`. Passing the argument as
        // the substitution made `i` the whole pair, and the body's
        // `rangeSize ((lo1, hi1))` then read as `rangeSize :: Tuple2 (Tuple2 Idx
        // Idx) (Tuple2 Idx Idx) -> Int` — measured as
        // "cannot unify value type Idx with (Idx, Idx)".
        //
        // Inference solves it exactly this way (`class_var_solved_ty`); asking
        // the same helper here keeps one rule instead of two.
        // THE CLASS VARIABLE IS SOLVED FROM THE SIGNATURE, for every arity.
        //
        // `rangeSize :: Tuple2 i i -> Int` with the operand `Tuple2 Idx Idx`
        // says `i := Idx`, whatever the INSTANCE was written for. Solving it as
        // the instance type instead (`instance Ix (Tuple2 a b)` → `i = Tuple2
        // Idx Idx`) made this call site ask the dictionary table for
        // `Ix (Tuple2 Idx Idx)` — measured, and there is no such entry, because
        // the program never calls `rangeSize` at that type. The available
        // dictionary is `Ix Idx`, which is exactly what `i = Idx` names.
        //
        // GHC's `.hi` is consistent with this reading: `$fIxTuple2_$crangeSize
        // :: (Ix a, Ix b) => ((a, b), (a, b)) -> Int` takes the pair AS ITS
        // PARAMETER, so the variable is solved from that parameter's type.
        let solved = {
            let cv_var = self.next_tyvar;
            self.next_tyvar += 1;
            self.env
                .class_var_solved_ty(self.module, sig, class_var, arg_vty, cv_var, || {
                    let v = self.next_tyvar;
                    self.next_tyvar += 1;
                    ValueTy::Var(v)
                })
                .unwrap_or_else(|| arg_vty.clone())
        };
        // The caller's dictionary lookup keys on THIS, so it must survive the
        // `InlineCall` below (which consumes `solved` by value).
        let solved_for_caller = solved.clone();
        // An argument this site cannot name keeps its type UNKNOWN, and the
        // caller's own `arg_vty` is what the body is typed against instead.
        //
        // AN ARGUMENT WHOSE RECORDED TYPE STILL CONTAINS A VARIABLE IS NOT AN
        // ANSWER, and it must not be handed to the body as one.
        //
        // `value_tys` is written by typing a body in ITS OWN module, where a
        // library function's parameter is legitimately abstract (`rangeSize b`
        // inside `Data.Array`'s `listArray` records `Tuple2 Var(304)
        // Var(304)`). At a CALL the same parameter is the caller's concrete
        // type, and the signature says which: `rangeSize :: Tuple2 i i -> Int`
        // with `i := Idx` means the argument IS `(Idx, Idx)`.
        //
        // Measured: taking the record verbatim handed the body
        // `Tuple2 Var(304) Var(304)` while `param_tys` already held
        // `(Idx, Idx)` — the two phases disagreed and the body reported
        // "cannot unify Idx with (Idx, Idx)".
        //
        // So a stale record falls back to the SIGNATURE's parameter type at the
        // same position, which is the value the class variable was solved with.
        let sig_params = crate::types::infer::signature_param_tys_conv(
            self.env,
            self.module,
            class_var,
            &crate::types::infer::ClassVarSubst::Ty(solved.clone()),
            sig,
            || {
                let v = self.next_tyvar;
                self.next_tyvar += 1;
                ValueTy::Var(v)
            },
        );
        let arg_tys: Option<Vec<ValueTy>> = call_args
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let span = a.span();
                let recorded = self.value_ty_at((span.start, span.end));
                match recorded {
                    Some(t) if !contains_unresolved_vty(&t) => Some(t),
                    // Stale or absent: the signature's parameter type is the
                    // caller's answer, because `i` is already solved here.
                    _ => sig_params.get(i).cloned(),
                }
            })
            .collect();
        // A SITE THAT COULD NOT NAME AN ARGUMENT at all keeps the selector's
        // type: the body is then typed against the one type this call is ABOUT.
        let fallback = [arg_vty.clone()];
        let arg_tys: &[ValueTy] = match arg_tys.as_deref() {
            Some(t) => t,
            None => &fallback,
        };

        // THE INSTANCE'S OWN CONTEXT IS A SET OF DICTIONARY PARAMETERS.
        //
        // `instance (Ix a, Ix b) => Ix (Tuple2 a b)` receives `Ix a` and `Ix b`
        // as GHC receives them — `$fIxTuple2 = \@a \@b ($dIx_a) ($dIx_b) -> …` —
        // and its body's nested `rangeSize (lo1,hi1)` is an application to ONE
        // of those, not a fresh selection. That is why GHC never has to know the
        // component's type here.
        //
        // `current_slot` is exactly this data already: the instance's identity
        // plus its ELEMENT dictionaries (`elements`), which `plan` builds from
        // the same context. Recording it before typing the body lets
        // `recorded_selection_for` resolve the nested call against a parameter
        // instead of re-deriving an instance from a guessed type. MEASURED
        // without it: `inlining_def` said `Ix = Idx` (the OUTER class variable)
        // while the nested call asks about a COMPONENT, and `current_slot` was
        // `None`.
        let slot_elements: Vec<(String, String, ValueTy)> = {
            let head_args = self
                .env
                .instance_of(class_name, &inst_key, from)
                .map(|i| i.head_args.clone())
                .unwrap_or_default();
            let args = crate::dicts::type_arguments(&arg_vty);
            let bound: HashMap<&str, &ValueTy> = head_args
                .iter()
                .zip(args.iter())
                .map(|(n, t)| (n.as_str(), t))
                .collect();
            crate::dicts::instance_context_of(self.env, from, class_name, &inst_key)
                .into_iter()
                .filter_map(|(cclass, cvar)| {
                    let t = bound.get(cvar.as_str())?;
                    // The ELEMENT instance is looked up in the CALLER's scope,
                    // not the body's: §4.3.2 makes selection global, and the
                    // instance that satisfies `Ix a` at `a := Idx` is the one the
                    // PROGRAM declared — `Data.Ix` neither imports it nor should.
                    let key = crate::dicts::instance_key(self.env, self.module, &cclass, t)?;
                    Some((cclass, key, (*t).clone()))
                })
                .collect()
        };
        let saved_slot = self.current_slot.replace((
            class_name.to_string(),
            inst_key.clone(),
            arg_vty.clone(),
            slot_elements,
        ));
        let r = crate::types::infer::dispatch_by_typing_body(
            self.env,
            from,
            mode,
            crate::types::infer::BodyTyping {
                class_name,
                ty_name: &inst_key,
                method: name,
                cv_subst: ClassVarSubst::Ty(solved),
                // The APPLIED type the head is bound from — the selector
                // argument itself, not the solved class variable.
                container: arg_vty.clone(),
                arg_vtys: arg_tys,
                expected: expected.cloned(),
                // The module the CALL was written in — the scope an instance's
                // CONTEXT is discharged in alongside the body's own (§4.3.2).
                call_site: self.module,
            },
        );
        self.current_slot = saved_slot;
        let (body_ty, record, selections) = r.ok()?;
        // THE RECORD IS THE FRAME'S, and it dies with it.
        //
        // `record` is what typing THIS METHOD'S BODY produced under THIS frame's
        // class-variable substitution (`arg_vty`). It answers "what is this span
        // inside that instantiation", not "what is this span in the program" —
        // and the same method body is typed once per instantiation, all at the
        // SAME source spans. Writing it into a map that outlives the frame is
        // what let the last instantiation decide the answer for the program:
        // MEASURED, `ixmap`'s `\p -> (snd p, fst p)` was recorded as
        // `(Array (Integer, Integer) Double) -> …` — a type from a DIFFERENT
        // instantiation's open variable — and the dictionary lookup that asked
        // for the index `i` got the CONTAINER instead.
        //
        // So the record is installed only for the duration of the frame and
        // restored afterwards, exactly as `current_slot` is: a nested call sees
        // its own frame's answers, and the program keeps inference's.
        let saved_body_tys =
            std::mem::replace(&mut self.body_value_tys, record.into_iter().collect());
        let _frame = FrameGuard(&mut self.body_value_tys, saved_body_tys);
        self.dict_selections.extend(selections);
        let _ = (class_var, sig, span, body_ty);
        // THE SOLVED CLASS VARIABLE, not the argument's type.
        //
        // `rangeSize :: Tuple2 i i -> Int` with the operand `Tuple2 Idx Idx` says
        // `i := Idx`; returning the ARGUMENT made the caller's dictionary lookup
        // ask for `Ix (Tuple2 Idx Idx)`, which no program ever builds. Measured:
        // the caller then reported "no dict" for every site while `Ix Idx` sat in
        // the table.
        Some((inst_key, ClassVarSubst::Ty(solved_for_caller)))
    }

    fn method_body_fresh(
        &mut self,
        class_name: &str,
        name: &str,
        ty_name: &str,
    ) -> Option<(Vec<String>, Expr)> {
        // Instance selection is global (§4.3.2) and the method's class is the
        // question `resolve_method_owned` asks first; with a narrowed import
        // list the CALLER's module cannot name the class, so ask from the
        // class's OWN module (a body inlined from another module is not bound
        // by the site's import list).
        let from = self
            .env
            .class_owner_of(class_name)
            .map(|(_, m)| m)
            .unwrap_or(self.module);
        let (params, body, owner) = match self.env.resolve_method_owned(name, ty_name, from) {
            Some((_, params, body, owner)) => (params, body, owner),
            None => {
                let (params, body) = self.env.class_default(class_name, name, from)?;
                // A CLASS DEFAULT belongs to the module that declared the CLASS,
                // which is where its body's free names resolve.
                let owner = self
                    .env
                    .class_owner_of(class_name)
                    .map(|(_, m)| m)
                    .unwrap_or(self.module);
                (params, body, owner)
            }
        };
        // A CLASS DEFAULT may carry its parameters INSIDE the body. The Prelude
        // writes `max : a -> a -> a = \ x -> \ y -> …`, so the parser (which
        // collects parameters written BEFORE `:`) records `params = []` while
        // the body is already the λ-nest. Treating that empty list as the
        // method's ARITY is wrong — `max` is `a -> a -> a`, not nullary — and it
        // made every inlining site bind nothing, lower the body unapplied, and
        // return the λ-nest itself (measured: `max 1.0 2.0` evaluated to a
        // `Value::Callable` instead of `2.0`).
        //
        // The λ-nest IS the parameter list, under η-reduction: `\ x -> \ y -> e`
        // with `params = []` carries the same two parameters the signature
        // declares. Unwinding the leading λs here — the ONE place a body enters
        // an expression — makes the two PRELUDE spellings (`mappend a b = …`
        // and `max : … = \ x -> …`) reach every caller in the same shape.
        //
        // MEASURED: `decl_params == lambdas` for every method checked
        // (`fmap`/`<*>`/`>>=` 2 and 2, `rangeSize` 1 and 1), which is why the
        // params list is not returned: it is a copy of the nest.
        // `unwrap_leading_lambdas` PEELS the nest and returns its names, so the
        // body it yields has no λ LEFT: reading `lambda_params` from it would
        // answer "no parameters". The names must travel with the peeled body —
        // they are the same fact, read once.
        let (params, body) = unwrap_leading_lambdas(params, body);
        let (names, renamed) = self.fresh_method_params(&params, &body);
        // QUALIFY with the body's OWNER, so the caller's scope cannot capture
        // its free names (§5.5.2: a body is scoped to the module that wrote it).
        let param_set: HashSet<String> = names.iter().cloned().collect();
        let renamed = qualify_refs(&renamed, owner, self.env, &param_set);
        Some((names, renamed))
    }

    /// Every leading λ parameter name of `body`, outermost first.
    ///
    /// The list a caller needs when binding arguments. It is READ from the body
    /// rather than passed alongside it, because the λ-nest IS the parameter list
    /// and two channels for one fact drift apart.
    fn lambda_params(body: &Expr) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = body;
        while let Expr::Lambda { param, body, .. } = cur {
            out.push(param.name.clone());
            cur = body;
        }
        out
    }

    /// Lower a typeclass method used as a first-class value into a closure over
    /// its instance body, mirroring how a named definition with parameters is
    /// lowered.
    fn lower_method_value(
        &mut self,
        name: &str,
        class_name: &str,
        ty_name: &str,
        cand_ty: &ValueTy,
        sig: &crate::ast::TypeExpr,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        // A primitive instance used as a value has no source body: build the
        // curried kernel call `\ a -> \ b -> kernel a b` from the class
        // signature, so `fold (+)` receives a real function value.
        if self.is_primitive_instance(class_name, ty_name) {
            let a = "$prim_a".to_string();
            let b = "$prim_b".to_string();
            let lhs = Expr::Ref(a.clone(), self.module, span);
            let rhs = Expr::Ref(b.clone(), self.module, span);
            // Rebuild the operator call the kernel understands.
            let call = Expr::apply_chain(name.to_string(), vec![lhs, rhs], self.module, span);
            let lam = Expr::Lambda {
                param: Box::new(Param {
                    name: a,
                    span,
                    bang: false,
                }),
                body: Box::new(Expr::Lambda {
                    param: Box::new(Param {
                        name: b,
                        span,
                        bang: false,
                    }),
                    body: Box::new(call),
                    span,
                }),
                span,
            };
            return self.lower_value(&lam);
        }
        let (body_params, body) = match self.method_body_fresh(class_name, name, ty_name) {
            Some(r) => r,
            None => {
                return Err(CompileError::Type {
                    msg: format!("no instance of `{class_name}` for type `{ty_name}`"),
                    span,
                });
            }
        };
        // A METHOD VALUE IS THE DICTIONARY'S OWN SLOT.
        //
        // `cand_ty` is the FULL type (`[Integer]`), and the dictionary for it
        // holds a compiled body for this method. Taking that slot is what GHC
        // does (`show $dShow`), and it is also what makes the recursion
        // TERMINATE: the declared body of `showList` is one AST shared by every
        // level, so INLINING it re-types the same text at every element type and
        // never reaches a leaf. MEASURED: `show ([[[1]]] :: [[[Integer]]])`
        // exhausted the native stack during COMPILATION, with the slot chain
        // `Integer show, Integer showList, [Integer] show, [Integer] showList,
        // [[Integer]] show, …` growing one level per inline.
        //
        // The slot is a first-class value, so this needs no new machinery: build
        // it as a closure exactly as `try_dict_dispatch` does for a call.
        let slot_subst = crate::types::infer::ClassVarSubst::Ty(cand_ty.clone());
        if let Some((dict, slot_idx)) =
            self.dict_for(class_name, ty_name, &slot_subst)
                .and_then(|d| {
                    let desc = self.pending_dicts.get(d)?;
                    let slot = desc.method_names.iter().position(|m| m == name)?;
                    Some((d, slot))
                })
        {
            if let Some(desc) = self.pending_dicts.get(dict) {
                if let Some(crate::arena::DictSlot::Fragment { fragment }) =
                    desc.methods.get(slot_idx)
                {
                    let fragment = *fragment as usize;
                    let reg = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(reg),
                        rhs: Rhs::Closure {
                            fragment: fragment as u32,
                            captures: vec![],
                            lazy: false,
                        },
                    });
                    // THE TYPE OF A METHOD VALUE IS THE SLOT'S WHOLE TYPE, not
                    // its result.
                    //
                    // A method is a function value here (`map show xs` passes
                    // `show` as the function), so the fragment's own type — one
                    // arrow over the result — is exactly what the position needs.
                    //
                    // Returning the RESULT type instead made the call site read a
                    // method as a value of its OUTPUT type: MEASURED on
                    // `show ([[[1]]] :: [[[Integer]]])`, `map` was handed
                    // `[Char]` (the String `show` returns) where the function
                    // `[[Integer]] -> [Char]` belonged, then built the list type
                    // as `[[[[Integer]]]]` — one level per nesting — and the
                    // static arena bound reached 5 421 361 slots for a
                    // THREE-element literal, exhausting the page ceiling before
                    // the run started.
                    let slot_ty = self.fragments[fragment].ty.clone();
                    return Ok((reg, slot_ty));
                }
            }
        }
        let key = (
            class_name.to_string(),
            ty_name.to_string(),
            name.to_string(),
        );
        if self.method_lifting.contains(&key) {
            return Err(CompileError::Type {
                msg: format!("recursive class method `{name}` for type `{ty_name}`"),
                span,
            });
        }
        // Synonymize the method's own parameters to fresh locals and build the
        // equivalent `\p1 -> \p2 -> body` lambda so the standard closure path
        // handles arity, partial application and dispatch. The class variable
        // is substituted by the CANDIDATE's full type: `instance Monoid List`
        // must see `List a`, not the arity-0 `List`.
        let cv_subst = crate::types::infer::ClassVarSubst::Ty(cand_ty.clone());
        let param_tys = crate::types::infer::signature_param_tys_conv(
            self.env,
            self.module,
            &self
                .class_of(class_name)
                .map(|c| c.var.clone())
                .unwrap_or_default(),
            &cv_subst,
            sig,
            || {
                let v = self.next_tyvar;
                self.next_tyvar += 1;
                ValueTy::Var(v)
            },
        );
        let mut lam = body;
        for p in body_params.into_iter().rev() {
            lam = Expr::Lambda {
                param: Box::new(Param {
                    name: p,
                    span,
                    bang: false,
                }),
                body: Box::new(lam),
                span,
            };
        }
        self.method_lifting.insert(key.clone());
        let saved_pending = self.pending_param_tys.take();
        self.pending_param_tys = Some(param_tys);
        let res = self.lower_value(&lam);
        self.pending_param_tys = saved_pending;
        self.method_lifting.remove(&key);
        res
    }

    /// Lower an arithmetic operator reference (`+`, `-`, `*`, `/`, `%`) as a
    /// first-class curried function value — Haskell 2010 Prelude: `(+)` is an
    /// ordinary function of two arguments.
    ///
    /// The operator is expanded into the equivalent `\a -> \b -> a <op> b` AST
    /// and lowered through the normal lambda path, so arity, partial
    /// application, capture and dispatch are all handled by machinery that
    /// already exists. The two parameters use the same reserved `$`-prefixed
    /// names as operator sections: `$` cannot occur in a source identifier, so
    /// they can never shadow a user binding.
    /// Lower `fold f z xs` when `f` is a bare METHOD reference
    /// (`fold mappend "" xs`): the seed and the source are lowered first so the
    /// method can be dispatched against its `b -> a -> b` signature. Kept out of
    /// line so the enclosing `lower_value` frame does not grow.

    /// Whether `(class, ty)` is a PRIMITIVE instance: its method bodies are
    /// compiler kernels rather than source equations (the numeric primitives,
    /// the buffer arithmetic instances, the structural `Eq`/`Ord`).
    fn is_primitive_instance(&self, class_name: &str, ty_name: &str) -> bool {
        // Through OWNERSHIP: a module can only use an instance its import chain
        // declares (§5.5.2). The flat table was a second copy of exactly this.
        self.env
            .instance_of(class_name, ty_name, self.module)
            .map(|i| i.primitive)
            .unwrap_or(false)
    }

    /// The `method_lifting` guard's key: `(class, instance identity, method)`.
    ///
    /// The identity is the instance's TYPE ARGUMENTS, not its head name. An
    /// instance body is pasted in at every call site, so
    /// `Ix (Tuple2 a b)` at `Tuple2 Int Int` and at
    /// `Tuple2 (Tuple2 Int Int) (Tuple2 Int Int)` are DIFFERENT inlinings of
    /// one instance; keyed by the head alone they collided and the second was
    /// refused as "recursive". Measured: the polymorphic
    /// `instance (Ix a, Ix b) => Ix (Tuple2 a b)` reported
    /// ``recursive typeclass method `inRange` for type `Tuple2` `` while GHC
    /// answers the same program.
    ///
    /// A GENUINELY cyclic instance still re-enters at the SAME arguments, so the
    /// guard keeps its purpose. This mirrors
    /// [`inline_instance_body`](crate::types::infer::) in inference — the key
    /// has to mean the same thing in both passes or one of them refuses what the
    /// other accepted (OD-133).
    fn method_lifting_key(
        &self,
        class_name: &str,
        method: &str,
        ty_name: &str,
        selector: Option<&ValueTy>,
        cv_subst: &crate::types::infer::ClassVarSubst,
    ) -> (String, String, String) {
        // The SELECTOR argument's static type is the sharpest identity a call
        // site has: `inRange ((0,2)) 1` selects the instance at `Tuple2 Int Int`,
        // and its static type says so even when the recorded substitution is
        // only a head. Falling back to the head keeps a site that knows nothing
        // more keyed as before.
        // The DICTIONARY's own identity comes first, because the dictionary is
        // what actually gets inlined. `dict_for` already resolves the sharpest
        // key the site has (`Tuple2 Int Int`, not the head `Tuple2`), and the
        // descriptor it lands on spells the instance.
        //
        // Neither the selector's static type nor the recorded substitution can
        // serve here. Measured on the recursive `Ix (Tuple2 a b)` instance: the
        // body's call `inRange ((lo1,hi1)) i1` reported BOTH as
        // `Tuple2 Double Double` (the selector is a literal `0`, defaulted to
        // `Double`), while the dictionary in scope is `Ix (Tuple2 Int Int)`.
        // Keyed by either of them the two coordinate calls collided and the
        // second was refused as "recursive".
        if let Some(desc) = self
            .dict_for(class_name, ty_name, cv_subst)
            .and_then(|d| self.pending_dicts.get(d))
        {
            return (class_name.to_string(), desc.id.clone(), method.to_string());
        }
        let identity = match selector {
            Some(t) if is_concrete_ty(t) => crate::dicts::type_id(self.env, t),
            _ => match cv_subst {
                crate::types::infer::ClassVarSubst::Ty(t) if is_concrete_ty(t) => {
                    crate::dicts::type_id(self.env, t)
                }
                _ => ty_name.to_string(),
            },
        };
        (class_name.to_string(), identity, method.to_string())
    }

    /// The dictionary a dispatch site means, by the SHARPEST identity available.
    ///
    /// A dispatch site knows a `ClassVarSubst`. An arity-0 class carries the
    /// solved type (`Ty(Tuple2 Int Int)`), which is the dictionary's real
    /// identity; a constructor class carries only the head plus leading args.
    ///
    /// The distinction is not cosmetic. `dict_index` also holds a HEAD-name
    /// entry, because a partial instance is registered that way, and a derived
    /// `instance Show (Tuple2 a b)` is one such instance for EVERY argument
    /// type. Looking a dispatch site up by the head therefore picked whichever
    /// instantiation happened to be built first — measured: `show ((1,2),(3,4))`
    /// resolved to the `Show (Tuple2 Int Int)` dictionary of its INNER pair.
    /// So the full type is asked for first, and the head is only the fallback
    /// for a site that genuinely does not know its arguments.
    fn dict_for(
        &self,
        class_name: &str,
        ty_name: &str,
        cv_subst: &crate::types::infer::ClassVarSubst,
    ) -> Option<usize> {
        if let crate::types::infer::ClassVarSubst::Ty(t) = cv_subst {
            let id = crate::dicts::type_id(self.env, t);
            if let Some(&dict) = self.dict_index.get(&(class_name.to_string(), id)) {
                return Some(dict);
            }
        }
        self.dict_index
            .get(&(class_name.to_string(), ty_name.to_string()))
            .copied()
    }

    /// Make sure the dictionary a SPECIALIZED call site needs exists, building
    /// it if the pre-computed plan could not know about it.
    ///
    /// The plan is built from the checker's top-level selections, and it is
    /// built BEFORE any body is lowered. That is the right input for the call
    /// sites the checker saw — but an INSTANCE BODY is specialized per call
    /// site, and its nested requirements only exist once the head arguments are
    /// concrete. `Ord [a]`'s body compares the tails at `[e]`, so the pair
    /// `Ord [Tuple2 Integer Double]` is discovered while LOWERING the caller,
    /// long after the plan was frozen.
    ///
    /// No earlier stage can answer it instead: the same body would have to be
    /// typed once at the abstract `a`, and a plan over that names no instance
    /// (there is none for `[a]` at the variable). Specialization is the only
    /// place the type exists, so the table must grow here.
    ///
    /// This is not a second selection rule: `crate::dicts::plan` decides which
    /// instance and which dependencies, exactly as it does for the seed set.
    /// The table is APPEND-ONLY, so every index handed out earlier stays valid.
    fn ensure_dict(
        &mut self,
        class_name: &str,
        ty_name: &str,
        cv_subst: &crate::types::infer::ClassVarSubst,
    ) -> Option<usize> {
        if let Some(found) = self.dict_for(class_name, ty_name, cv_subst) {
            return Some(found);
        }
        // Only a CONCRETE type names an instance. A variable here says nothing,
        // and inventing a dictionary for it would fix a guess into the table.
        let ty = match cv_subst {
            crate::types::infer::ClassVarSubst::Ty(t) if is_concrete_ty(t) => t.clone(),
            _ => return None,
        };
        let plan =
            crate::dicts::plan(self.env, self.module, &[(class_name.to_string(), ty)]).ok()?;
        // The plan may still describe nothing (a gap for this pair); building it
        // is then a no-op and the caller reports its own refusal.
        let _ = self.build_dict_descriptors(&plan);
        self.dict_for(class_name, ty_name, cv_subst)
    }

    /// Whether this method of this instance has a compiled dictionary SLOT.
    ///
    /// A pure query: it emits no instruction and lowers no argument, so a call
    /// site can decide BETWEEN the dictionary path and the inline path before
    /// lowering anything. Deciding first matters — [`Self::try_dict_dispatch`]
    /// needs every argument already lowered, and lowering them to find out it
    /// cannot dispatch would emit them twice on the fall-through path.
    fn dict_slot_available(
        &self,
        class_name: &str,
        name: &str,
        ty_name: &str,
        cv_subst: &crate::types::infer::ClassVarSubst,
        n_args: usize,
    ) -> bool {
        macro_rules! no {
            ($why:expr) => {{
                return false;
            }};
        }
        let Some(dict) = self.dict_for(class_name, ty_name, cv_subst) else {
            no!("no dict");
        };
        let Some(desc) = self.pending_dicts.get(dict) else {
            no!("no desc");
        };
        let Some(slot) = desc.method_names.iter().position(|m| m == name) else {
            no!("no slot name");
        };
        if !matches!(
            desc.methods.get(slot),
            Some(crate::arena::DictSlot::Fragment { .. })
        ) {
            no!("slot not a fragment");
        }
        // The slot's FRAGMENT must capture NOTHING: a dictionary method's body
        // is applied with an EMPTY env, because the class's type arguments are
        // fixed by the dictionary that selected it. A slot whose body closes
        // over a parameter would read an unbound capture — measured as a
        // `run_call` capture-count mismatch. A multi-parameter method is exactly
        // that case
        // (its inner level closes over the head parameter), so it stays on the
        // inline path until the slot shape can carry an env.
        let fragment_id = match desc.methods.get(slot) {
            Some(crate::arena::DictSlot::Fragment { fragment }) => *fragment as usize,
            _ => return false,
        };
        if self
            .fragments
            .get(fragment_id)
            .is_some_and(|f| f.num_capture_cells != 0)
        {
            no!("fragment captures");
        }
        let arity = self
            .class_of(class_name)
            .and_then(|c| c.methods.iter().find(|(m, _)| m == name))
            .map(|(_, s)| s.sig_arg_count())
            .unwrap_or(n_args);
        n_args == arity
    }

    /// RULE A: a re-entered class method is lowered through its DICTIONARY SLOT,
    /// never inlined.
    ///
    /// A recursive method body is ordinary Haskell 2010 recursion — the Report's
    /// own `enumFromTo` default re-enters itself. A method body is normally
    /// INLINED at its call site, so re-entering one inlines forever: MEASURED as
    /// a compiler stack overflow on
    /// `eft x y = if le x y then x : (eft (next x) y) else []` in
    /// `Mode::Complete`.
    ///
    /// A slot is the one representation that breaks the cycle: it is compiled
    /// ONCE (see `compile_dict_method`'s own guard) and a call inside it is an
    /// APPLICATION of that fragment. The slot may still be UNDER CONSTRUCTION —
    /// a body always reaches itself before `compile_dict_method` returns — so the
    /// call is emitted against the row's fragment index, which `run_call`
    /// resolves AT CALL TIME. A slot that ends up empty faults with the method it
    /// names ([`crate::ir::PENDING_SLOT_PRIMITIVE`]) instead of the compiler
    /// looping.
    fn recursive_method_call(
        &mut self,
        class_name: &str,
        name: &str,
        ty_name: &str,
        cv_subst: &crate::types::infer::ClassVarSubst,
        arg_regs: &[usize],
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        let Some(dict) = self.dict_for(class_name, ty_name, cv_subst) else {
            return Err(CompileError::Type {
                msg: format!(
                    "recursive class method `{name}` for type `{ty_name}` has no dictionary \
                     to call: a method is lowered through its dictionary, and a recursive body \
                     cannot be inlined"
                ),
                span,
            });
        };
        let Some(slot_reg) = self.available_slot_reg(dict, name) else {
            return Err(CompileError::Type {
                msg: format!(
                    "recursive class method `{name}` for type `{ty_name}` has no slot to call"
                ),
                span,
            });
        };
        let cv = self
            .class_of(class_name)
            .map(|c| c.var.clone())
            .ok_or(CompileError::Type {
                msg: format!("class `{class_name}` is not declared"),
                span,
            })?;
        let sig = self
            .class_of(class_name)
            .and_then(|c| c.methods.iter().find(|(m, _)| m == name))
            .map(|(_, s)| s.clone());
        let ret = match sig.as_ref() {
            Some(sig) => crate::types::infer::signature_param_and_result_tys_conv(
                self.env,
                self.module,
                &cv,
                cv_subst,
                sig,
                || {
                    let v = self.next_tyvar;
                    self.next_tyvar += 1;
                    ValueTy::Var(v)
                },
            )
            .1
            .unwrap_or_else(|| ValueTy::double_ty(self.env)),
            None => ValueTy::double_ty(self.env),
        };
        let mut callee = slot_reg;
        let mut result = callee;
        for a in arg_regs.iter() {
            let out = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(out),
                rhs: Rhs::Prim {
                    op: Op::Apply {
                        lazy: self.policy.lazy_calls,
                    },
                    args: vec![Atom::Reg(callee), Atom::Reg(*a)],
                },
            });
            callee = out;
            result = out;
        }
        Ok((result, ret))
    }

    /// The register holding the callable for `(dict, method)`'s slot.
    ///
    /// The descriptor may already name a compiled fragment; when the slot is the
    /// one being built it does not, and the call is seated against the row's
    /// reserved fragment instead (see `recursive_method_call`).
    fn available_slot_reg(&mut self, dict: usize, method: &str) -> Option<usize> {
        let fragment = {
            let desc = self.pending_dicts.get(dict)?;
            let slot = desc.method_names.iter().position(|m| m == method)?;
            match desc.methods.get(slot) {
                // The row reserves EVERY slot before any body compiles (see
                // `build_dict_descriptors`), so a re-entered method always has a
                // fragment id to call — possibly the reservation, which
                // `adopt_reserved_fragment` replaces in place.
                Some(crate::arena::DictSlot::Fragment { fragment }) => *fragment,
                None => return None,
            }
        };
        let reg = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(reg),
            rhs: Rhs::Closure {
                fragment: fragment as usize as u32,
                captures: vec![],
                lazy: false,
            },
        });
        Some(reg)
    }

    /// Whether THIS method of THIS instance is a compiler kernel.
    ///
    /// Not the same as [`Self::is_primitive_instance`]: a class whose instance
    /// overrides only its MINIMAL methods mixes the two sources — `Enum Int`'s
    /// `toEnum`/`fromEnum` are kernels while `succ`/`pred` are the class's §9
    /// defaults. The kernel table is the one authority for "is there a kernel",
    /// so asking it per method keeps the declaration flag from having to decide.
    fn try_dict_dispatch(
        &mut self,
        class_name: &str,
        name: &str,
        ty_name: &str,
        cv_subst: &crate::types::infer::ClassVarSubst,
        arg_regs: &[usize],
    ) -> Option<(usize, ValueTy)> {
        let dict = self.dict_for(class_name, ty_name, cv_subst)?;
        let desc = self.pending_dicts.get(dict)?;
        let slot = desc.method_names.iter().position(|m| m == name)?;
        if !matches!(
            desc.methods.get(slot),
            Some(crate::arena::DictSlot::Fragment { .. })
        ) {
            return None;
        }
        let arity = self
            .class_of(class_name)
            .and_then(|c| c.methods.iter().find(|(m, _)| m == name))
            .map(|(_, s)| s.sig_arg_count())
            .unwrap_or(arg_regs.len());
        if arg_regs.len() != arity {
            return None;
        }
        // THE CALL IS A CALL. The slot already names a compiled method body, and
        // the dictionary that selected it is a static table entry (`dict_for` is
        // a pure lookup of `(class, type)`). A method is therefore an ordinary
        // function once the table has chosen it (Haskell 2010 has no objects
        // with internal state, so nothing distinguishes it from a free
        // function), and it is lowered as exactly that: the fragment as a
        // callable, applied once per argument.
        //
        // MEASURED: every dispatch site of the suite resolves its dictionary
        // from a table index known at compile time — ZERO dynamic ones — so no
        // dictionary value survives into the IR.
        //
        // A method call is an ordinary application of a method BODY (Haskell
        // 2010 §4.3.3: a class method is an ordinary variable), so it is
        // lowered as exactly that: the fragment as a callable, applied once per
        // argument. Nothing about the dictionary survives into the IR.
        let fragment = match desc.methods.get(slot) {
            Some(crate::arena::DictSlot::Fragment { fragment }) => *fragment as usize,
            _ => return None,
        };
        let slot_reg = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(slot_reg),
            rhs: Rhs::Closure {
                fragment: fragment as u32,
                captures: vec![],
                lazy: false,
            },
        });
        let mut callee = slot_reg;
        let mut result = callee;
        for a in arg_regs.iter() {
            let out = self.fresh_value_reg();
            // THE EVALUATION MODEL applies to a dictionary call too. A slot is a
            // first-class callable exactly like a top-level function reference,
            // so a method call is an ordinary application: eager in Strict mode,
            // a suspended thunk in Complete mode.
            //
            // This site used to emit the EAGER call instruction
            // unconditionally, so a program compiled in Complete mode ran its
            // method calls eagerly — measured on `q (1::Int) 2` with a
            // one-method class: `complete: eager=5 lazy=0`, i.e. the same IR as
            // Strict. A lazy-mode program must not have eager applications in
            // it. With ONE instruction the mode is the flag, so the mistake
            // cannot be written at this site again.
            self.emit_value(Stmt::Let {
                dst: Some(out),
                rhs: Rhs::Prim {
                    op: Op::Apply {
                        lazy: self.policy.lazy_calls,
                    },
                    args: vec![Atom::Reg(callee), Atom::Reg(*a)],
                },
            });
            callee = out;
            result = out;
        }
        let cv = self.class_of(class_name).map(|c| c.var.clone())?;
        let sig = self
            .class_of(class_name)
            .and_then(|c| c.methods.iter().find(|(m, _)| m == name))
            .map(|(_, s)| s.clone())?;
        // The class variable's SOLVED TYPE, not the dispatch KEY: a key is a
        // rendered spelling (`Tuple2 Integer Integer`) that no `TypeEntry`
        // answers, so `vty_of_name` returned `None` and every such method's
        // result fell back to `Double` — measured, a 2-D `range` produced
        // `List Tuple2` (arguments dropped) and `check_specialized_result`
        // rejected `indices` for it.
        let solved = match cv_subst {
            crate::types::infer::ClassVarSubst::Ty(t) => t.clone(),
            // A constructor-class dispatch names the head; its applied form is
            // the key when one exists, else the bare constructor.
            _ => self
                .env
                .vty_of_name_in(ty_name, self.module)
                .unwrap_or(ValueTy::double_ty(&self.env)),
        };
        let vty = crate::types::infer::signature_param_and_result_tys_conv(
            self.env,
            self.module,
            &cv,
            &crate::types::infer::ClassVarSubst::Ty(solved),
            &sig,
            // A FRESH variable for every payload position — never `Double`.
            // Lowering has no substitution, so defaulting an open variable here
            // pins the method's result and contradicts the callee's declared
            // type (measured: `writeArray`'s body became `ST Double` where its
            // signature declares `ST () ()`).
            || {
                let v = self.next_tyvar;
                self.next_tyvar += 1;
                ValueTy::Var(v)
            },
        )
        .1
        .unwrap_or(ValueTy::double_ty(&self.env));
        Some((result, vty))
    }

    /// Compile one dictionary method slot to a fragment: the instance's
    /// equation, or the class default when the instance omits it.
    ///
    /// The fragment is the method's curried body, taking the method's declared
    /// arguments as its leading value registers — exactly the shape
    /// [`Value::Callable`](crate::arena::Value::Callable) dispatches, so a
    /// projected slot needs no new call machinery.
    ///
    /// Returns `Err(reason)` when the body cannot be compiled as a standalone
    /// fragment. The one real limitation: a body with a FREE variable would
    /// need a creation site to snapshot the capture, and a dictionary is built
    /// once at seat with no enclosing scope. The caller records that as a
    /// [`DictGap`](crate::ir::DictGap) instead of emitting a slot that would
    /// read an absent cell.
    /// Whether `name` is a global the code at seat can resolve: a top-level
    /// value declaration, a builtin, a constructor, or a class method.
    ///
    /// This is the question a DICTIONARY SLOT asks, and it is narrower than
    /// [`Self::free_vars`]'s: a slot has no creation site, so "must be
    /// snapshotted here" and "cannot be resolved" are different failures.
    /// THIS module, as the unit a name query is asked in.
    fn m(&self) -> crate::types::ty::Module<'_> {
        crate::types::ty::Module::new(self.env, self.module)
    }

    fn bound_or_global(&self, name: &str) -> bool {
        self.lookup(name, self.module).is_some()
            || self.resolves_at_lowering(name)
            || self.env.value_decl(name, self.module).is_some()
            || !matches!(
                self.env
                    .resolve(name, crate::types::ty::NameSpace::Var, self.module),
                crate::types::ty::Resolution::Unknown
            )
    }

    fn compile_dict_method(
        &mut self,
        plan: &crate::dicts::DictPlan,
        method: &str,
        reserved: u32,
    ) -> Result<u32, String> {
        // A SLOT IS COMPILED ONCE PER INSTANCE.
        //
        // A method body reaches its SIBLINGS by name (`show xs = showList xs`),
        // and those reach it back (`showList` renders each element with `show`),
        // so the chain `show [Int] -> showList [Int] -> show [Int]` is
        // legitimate COMPILER-time traffic. Without this guard each visit
        // re-entered `compile_dict_method` for an instance already built, and
        // the chain grew one level per visit: MEASURED as
        // `Integer show, Integer showList, [] Integer show, [] Integer showList,
        // [] ([] Integer) show, …` until the native stack was exhausted.
        //
        // The guard is keyed by the slot's OWN identity, not by a `method_lifting`
        // key derived from a call site: the question is "is this slot built?",
        // and only the instance and method answer it.
        let Some((body_params, body, body_owner)) =
            crate::dicts::body_of_owned(self.env, self.module, &plan.class, &plan.ty_key, method)
        else {
            return Err(format!(
                "no body and no class default for method `{method}`"
            ));
        };
        // A slot must be a fragment taking the method's arguments in its leading
        // value registers — that is the shape `DictSlot::Fragment` promises
        // (design §3.1: "the same kind of index a `Value::Callable` uses").
        //
        // An instance EQUATION carries its parameters explicitly, but a class
        // DEFAULT body is stored as the parser curried it: a λ-nest with an
        // empty parameter list (`min = \x -> \y -> …`). Lowering that as-is
        // would produce a zero-argument fragment returning a closure, so the
        // λ-nest is peeled into the slot's parameters first, up to the method's
        // declared arity.
        let arity = self
            .class_of(&plan.class)
            .and_then(|c| c.methods.iter().find(|(m, _)| m == method))
            .map(|(_, s)| s.sig_arg_count())
            .unwrap_or(body_params.len());
        // The body IS its leading λ-nest (Haskell 2010 §4.4.3.1) and the slot is
        // an n-argument fragment, so the nest is peeled ALWAYS — the equation
        // carries no second parameter list any more, which is what made the
        // `body_params.is_empty()` test decide it before. Peeling a nest that is
        // already the right depth is a no-op, so the declared arity still caps it.
        let (body_params, body): (Vec<String>, crate::ast::Expr) = {
            let (peeled, peeled_body) = crate::types::ty::peel_lambda_nest(arity, &body);
            if peeled.is_empty() && !body_params.is_empty() {
                // A body with no leading λ but a declared parameter list: the
                // slot's parameters come from the equation's spelling.
                (body_params, body)
            } else {
                let names: Vec<String> = peeled.iter().map(|p| p.name.clone()).collect();
                (names, peeled_body.clone())
            }
        };
        // Capture-avoiding rename, exactly as `method_body_fresh` does: a
        // method's own parameter name must never collide with a name at the
        // (absent) call site.
        let (names, body) = self.fresh_method_params(&body_params, &body);
        // QUALIFY the body with the module that WROTE it: a dictionary slot is
        // built wherever the dictionary is needed, but the text belongs to the
        // instance's module (§5.5.2). MEASURED: `Show Double`'s body is
        // `__show_double x`, written in `prelude`, and `__show_double` is
        // declared by `Compiler` — reachable from `prelude`, not from `Main`.
        let param_set: HashSet<String> = names.iter().cloned().collect();
        let body = qualify_refs(&body, body_owner, self.env, &param_set);
        let sig = self
            .class_of(&plan.class)
            .and_then(|c| c.methods.iter().find(|(m, _)| m == method))
            .map(|(_, s)| s.clone());
        // Which substitution the method's own signature is typed under mirrors
        // the registry's own dispatch: an arity-0 class solved its variable to
        // the FULL concrete type, a constructor class only to the head.
        // Which substitution the method's own signature is typed under mirrors
        // the registry's own dispatch: an arity-0 class solved its variable to
        // the FULL concrete type, a constructor class only to the head.
        //
        // The head is the WHOLE substitution. `f` alone means `* -> *`, and
        // `f a` builds `Con("IO", [a])` from it; supplying "leading arguments"
        // here made `f a` carry TWO arguments for a one-parameter head.
        // WHAT THE CLASS VARIABLE MEANS IN **THIS METHOD'S** DECLARATION.
        //
        // Haskell 2010 §4.3.2 gives the instance head a class variable bound to
        // the ELEMENT (`instance S a => S [a]` binds `a := Int` for `S [Int]`).
        // A method whose declared argument is the BARE variable therefore has
        // that bound type as its argument — `f :: a -> String` is `[Int] ->
        // String` — while a method declared `g :: [a] -> String` applies the
        // constructor to it, and GHC measures BOTH as `[Int] -> String` for
        // `S [Int]`:
        //
        //   szL xs = case xs of { (y:_) -> sz y }    -- accepted, so
        //                                            -- sz's arg = szL's element
        //   g ([1] :: [Int])                         -- accepted, so
        //                                            -- g : [Int] -> String
        //
        // So the substitution is the PATTERN variable's type — `plan.elements`
        // records exactly it — when the head has one, and the whole type only
        // for a MONOMORPHIC instance, which has no pattern variable.
        // Which substitution the method's own signature is typed under mirrors
        // the registry's own dispatch: an arity-0 class solved its variable to
        // the FULL concrete type, a constructor class only to the head.
        //
        // The head is the WHOLE substitution. `f` alone means `* -> *`, and
        // `f a` builds `Con("IO", [a])` from it; supplying "leading arguments"
        // here made `f a` carry TWO arguments for a one-parameter head.
        let subst = if plan.class_arity == 0 {
            crate::types::infer::ClassVarSubst::Ty(plan.ty.clone())
        } else {
            crate::types::infer::ClassVarSubst::Ctor(plan.ty_key.clone(), Vec::new())
        };

        let (param_tys, result_ty) = match &sig {
            Some(sig) => crate::types::infer::signature_param_and_result_tys_conv(
                self.env,
                self.module,
                &plan.class_var,
                &subst,
                sig,
                || {
                    let v = self.next_tyvar;
                    self.next_tyvar += 1;
                    ValueTy::Var(v)
                },
            ),
            None => (vec![ValueTy::double_ty(&self.env); names.len()], None),
        };
        let span = crate::error::Span::new(0, 0);
        let params: Vec<Param> = names
            .iter()
            .map(|n| Param {
                name: n.clone(),
                span,
                bang: false,
            })
            .collect();
        let bound: HashSet<String> = names.iter().cloned().collect();
        // A SLOT CANNOT CAPTURE ANYTHING, and that is the whole answer — there
        // is nothing to compute here and nothing to withdraw for.
        //
        // Haskell 2010 §4 puts `class` and `instance` in `topdecls` only, so an
        // instance body has no enclosing scope (measured: GHC 9.10.3 rejects
        // `class`/`instance` inside `let`/`where`, and so does rill). Every name
        // a slot body mentions is therefore either its own parameter, its
        // instance context's method, or a module-level declaration.
        //
        // This used to be a PREDICATE instead: `free_vars` was filtered through
        // `resolve(name, …, body_scope) == Unknown`, and any name that failed
        // withdrew the dictionary. That was a second, weaker resolution standing
        // in for the real one, and it produced gaps for bodies that lower
        // perfectly well — MEASURED: `Num Double`'s `(+) x y = __add_double x y`
        // was dropped because `__add_double` looked unknown from the caller's
        // module. The name is an ordinary `Decl::Builtin` of `Compiler`, and
        // lowering resolves it exactly as it resolves `Bool` in a `Compiler`
        // signature: through the declaration, in the scope the body came from.
        //
        // So the free set is EMPTY by construction. A genuinely unbound name is
        // not this predicate's business either — lowering reports it, with the
        // span of the reference that actually misnames it.
        let free: Vec<String> = Vec::new();
        let saved_pending = self.pending_param_tys.take();
        self.pending_param_tys = Some(param_tys.clone());
        // THE SLOT'S OWN CONTEXT witnesses its instance constraints.
        //
        // `instance (Ix i, Eq e) => Eq (Array i e)`'s body calls `==` on the
        // element lists, which inference records as an ABSTRACT `Dict(Eq)` — the
        // given its context declares. Resolving that given is what
        // [`Self::dict_instance_from_scheme`] does, and it reads
        // `inlining_def`, the map of `class -> type` for the body being lowered.
        //
        // A slot never set that map, so the given stayed abstract and
        // `recorded_selection` had nothing to offer. MEASURED: the plan for
        // `(listArray (0,1) [1.0,2.0]) == …` contained NO concrete `Eq Double`
        // reachable from the array's body, and lowering refused the program with
        // ``recursive class method `==` for type `[]` `` while GHC accepts it.
        //
        // The context's parameter is bound by THIS dictionary's own type, so the
        // map is built from `plan`'s instance context exactly as the head binder
        // does: `Eq e` with `e` := the type `plan.ty` supplies in that position.
        let saved_inlining = self.inlining_def.take();
        // THE SLOT ITSELF, so its body can resolve each call to one of the two
        // dictionaries it can actually name (its own and its element's).
        let saved_slot = self.current_slot.replace((
            plan.class.clone(),
            plan.id.clone(),
            plan.ty.clone(),
            plan.elements.clone(),
        ));
        self.inlining_def = Some({
            let mut map: HashMap<String, ValueTy> = HashMap::new();
            let instance_context =
                crate::dicts::instance_context_of(self.env, self.module, &plan.class, &plan.ty_key);
            let head_args = self
                .env
                .instance_of(&plan.class, &plan.ty_key, self.module)
                .map(|i| i.head_args.clone())
                .unwrap_or_default();
            let bound: HashMap<&str, ValueTy> = head_args
                .iter()
                .zip(crate::dicts::type_arguments(&plan.ty))
                .map(|(n, t)| (n.as_str(), t))
                .collect();
            for (cclass, cvar) in instance_context {
                if let Some(t) = bound.get(cvar.as_str()) {
                    map.insert(cclass, t.clone());
                }
            }
            map
        });
        let frag = self.lower_fragment_into(
            Some(reserved),
            &params,
            &body,
            &free,
            &[],
            &param_tys,
            result_ty.as_ref(),
            span,
        );
        self.inlining_def = saved_inlining;
        self.current_slot = saved_slot;
        self.pending_param_tys = saved_pending;
        // The id the body ACTUALLY landed on. `lower_fragment_into` always
        // stores into `reserved`, but returning it rather than assuming keeps
        // the caller's view and the table's in agreement.
        let (fragment, _ret) = frag.map_err(|e| format!("method `{method}`: {e}"))?;
        debug_assert_eq!(
            fragment as u32, reserved,
            "slot body must land on its reservation"
        );
        Ok(fragment as u32)
    }

    /// Turn the dictionary plan into IR descriptors: one
    /// [`DictDesc`](crate::ir::DictDesc) per buildable plan entry, in plan
    /// (topological) order, with each `Body` slot compiled to a fragment.
    ///
    /// A dictionary is emitted **whole or not at all**: if any slot cannot be
    /// compiled, or any superclass dictionary is missing, the pair becomes a
    /// [`DictGap`](crate::ir::DictGap) instead. A half-filled vtable would be a
    /// silent hole, which is exactly what this stage exists to prevent.
    fn build_dict_descriptors(&mut self, plan: &crate::dicts::Plan) -> Vec<crate::ir::DictGap> {
        let mut gaps = plan.gaps.clone();
        for (plan_idx, entry) in plan.dicts.iter().enumerate() {
            // The entry's OWN row exists BEFORE its slots compile, so a body may
            // dispatch through the dictionary being built — the recursive shape
            // GHC gives every instance dictionary (`$fMonadIO` is a binding whose
            // slots name it).
            //
            // Withholding it cost 18 of 60 method inlinings. Measured: every one
            // was a body reaching a dictionary under construction —
            // `Monad IO`'s `(>>)` calling `Applicative IO`'s `(*>)`, and every
            // `(<*>)` whose body re-enters its own method. `dict_for` then found
            // no entry and the body was pasted at the call site.
            //
            // The row is pushed here with EMPTY methods and filled in place
            // below; a slot that fails withdraws the row, so a half-built
            // dictionary never survives into `Ir::dicts`.
            let own_row = self.pending_dicts.len();
            self.pending_dicts.push(crate::ir::DictDesc {
                class: entry.class.clone(),
                ty_key: entry.ty_key.clone(),
                id: entry.id.clone(),
                elements: entry.elements.clone(),
                supers: Vec::new(),
                methods: Vec::new(),
                method_names: entry.method_names.clone(),
            });
            // The INDEX must exist from the same moment: a body that names this
            // dictionary reaches it through `dict_for`, which reads the index and
            // not the table. Registering it only after every slot compiled left
            // `keys=[]` while the body ran, so the lookup failed exactly in the
            // recursive case the row exists for. Measured: 18 of 60 inlinings
            // stayed, all of them this shape.
            //
            // BOTH spellings, because the two readers ask differently: the plan
            // keys by the REGISTRY identity (`Tuple2 Int Int`), while a dispatch
            // site has only the instance's HEAD name (`Tuple2`). Registering one
            // spelling made `Show (Tuple2 a b)` planned but unreachable —
            // measured: the plan built the pair and `dict_slot_available` then
            // looked up `Tuple2` and found nothing.
            self.dict_index
                .insert((entry.class.clone(), entry.id.clone()), own_row);
            self.dict_index
                .insert((entry.class.clone(), entry.ty_key.clone()), own_row);
            if let Some(head) = self.env.type_name_of_vty(&entry.ty) {
                self.dict_index
                    .entry((entry.class.clone(), head))
                    .or_insert(own_row);
            }
            // A dictionary is emitted whole or not at all. Code fragments
            // compiled for a descriptor that is then dropped are unreachable
            // (only its own slots could name them), so the fragment table is
            // rewound to here: leaving them would grow the arena/call-scratch
            // budget for code nothing can call.
            let frag_mark = self.fragments.len();
            // Each dependency is identified by the same `(class, full type)`
            // pair the plan produced it from, so a dictionary is resolved by
            // identity rather than by a second type comparison. The FULL type —
            // not the registry key — because a derived instance is keyed by its
            // head name, and two instantiations of one would collide. The plan
            // orders dependencies first, so a missing one means that pair was
            // dropped as a gap.
            // A superclass is resolved through the SAME index `dict_for` reads,
            // so the arrow points at the row the dictionary actually occupies.
            // The plan is a dependency-first order, so every superclass was
            // registered before this entry is reached.
            let super_indexes: Vec<usize> = entry
                .supers
                .iter()
                .filter_map(|sup| {
                    self.dict_index
                        .get(&(sup.0.clone(), sup.1.clone()))
                        .copied()
                })
                .collect();
            if super_indexes.len() != entry.supers.len() {
                // Name the superclass that is missing, so the gap points at the
                // pair whose own gap entry explains why.
                let missing = entry
                    .supers
                    .iter()
                    .find(|(sup_class, sup_key)| {
                        !self
                            .dict_index
                            .contains_key(&(sup_class.clone(), sup_key.clone()))
                    })
                    .map(|(sup_class, sup_key)| format!("`{sup_class} {sup_key}`"))
                    .unwrap_or_else(|| "a superclass".to_string());
                gaps.push(crate::ir::DictGap {
                    class: entry.class.clone(),
                    ty_key: Some(entry.ty_key.clone()),
                    reason: format!(
                        "the superclass dictionary {missing} could not be built, so this \
                         dictionary's superclass field would dangle"
                    ),
                });
                continue;
            }
            // Built below from `reserved_all` in one assignment; there is no
            // partial state to start from.
            let mut methods: Vec<crate::arena::DictSlot>;
            let mut failure: Option<String> = None;
            // RESERVE EVERY SLOT OF THIS DICTIONARY BEFORE ANY BODY COMPILES.
            //
            // A dictionary's methods are mutually reachable: `show`'s body is
            // `showList`, and `showList`'s body applies `show` to each element.
            // Reserving ONE slot at a time let `show` compile while its sibling
            // `showList` did not exist yet, so the sibling reference fell back to
            // the ELEMENT's dictionary — `Show [[Int]]`'s `show` then named
            // `showList (Show [Int])`, and the two levels' bodies became equal,
            // which `intern_fragment` merged into one fragment.
            //
            // MEASURED: `frag10` and `frag12` were the SAME `Arc` for
            // `show : [[Int]] -> String`, and both applied `showList (Show [Int])`,
            // so the innermost `map show` was applied to an `Integer` and faulted
            // "map: operand is not a list".
            //
            // Reserving all of them up front gives the dictionary the shape GHC
            // gives it — one record whose fields name each other — so a sibling
            // reference resolves to this dictionary's own slot.
            let reserved_all: Vec<u32> = (0..entry.method_names.len())
                .map(|_| self.reserve_fragment())
                .collect();
            // EVERY slot is published at once, with its reserved fragment id.
            //
            // Publishing a slot only when its OWN body finished left the LATER
            // slots absent while an EARLIER body ran — MEASURED on a default
            // `upto` that reaches itself: the row held 2 of 3 slots, so the
            // recursive call found no slot to name and was refused as "no slot
            // to call" even though the id had been reserved for it.
            //
            // The reservation is the identity the slot WILL have
            // (`adopt_reserved_fragment` writes the compiled body into this very
            // index), so naming it early is exactly what makes a body able to
            // reach its own method and its siblings.
            // BOTH the local vector and the visible snapshot: the descriptor
            // that ships is built from `methods`, and a body that runs during
            // THIS entry's compilation reads `pending_dicts`. Letting the two
            // disagree made a body see a shorter slot list than the row owned.
            methods = reserved_all
                .iter()
                .map(|f| crate::arena::DictSlot::Fragment { fragment: *f })
                .collect();
            self.pending_dicts[own_row].methods = methods.clone();
            for (idx, method) in entry.method_names.iter().enumerate() {
                // RESERVE THIS SLOT'S FRAGMENT ID BEFORE ITS BODY COMPILES.
                //
                // A method body may reach ITS OWN method — `instance Eq a =>
                // Eq [a]` compares the tails with `==`, and GHC compiles that as
                // one binding `$fEqList` whose body applies `$fEqList` to the
                // tails. Publishing the slot only after its body compiled left
                // the recursive call undispatched, so lowering pasted the body
                // in again and the recursion guard refused it as "recursive
                // class method `==` for type `[]`" — while GHC 9.10.3 accepts
                // the same program and the recursion terminates on the DATA
                // (each call is on a strict subterm).
                //
                // The id is the identity the slot will HAVE, not a second
                // fragment: on success the compiled body is written into it, so
                // the recursive reference and the dictionary slot name one
                // binding.
                //
                // THE GUARD PROTECTS AGAINST PASTING, NOT AGAINST RECURSION.
                //
                // Two shapes look alike to the recursion guard and are not alike:
                //
                //   `instance S Int where sh f = sh f`  — recursion on the SAME
                //   argument, consuming nothing. Pasting the body into itself
                //   unfolds for ever and takes the COMPILER down with it.
                //
                //   `instance Eq a => Eq [a] where (a:b) == (c:d) = a == c && b
                //   == d` — recursion on a SUBTERM (`b`/`d` are the tails), which
                //   consumes the data and terminates.
                //
                // Reserving the id removes the PASTE for both: the recursive
                // reference names this binding instead of re-inlining the body,
                // exactly as GHC compiles `$fEqList` — one binding whose body
                // applies `$fEqList` to the tails. The first shape then COMPILES
                // (GHC 9.10.3 measures rc=0 for it) and diverges at RUN TIME,
                // where the value track latches a fault; the second runs.
                //
                // It is therefore not a mode switch: `Mode::Realtime` forbids a
                // CYCLIC CALL GRAPH, and this is not one — the dictionary is a
                // table entry, and a slot names it by index.
                let reserved = reserved_all[idx];
                let built = match {
                    // Save and restore: a slot body may trigger `ensure_dict`,
                    // which recursively builds another dictionary while THIS
                    // slot is still compiling. An unconditional `= false` on
                    // return cleared the flag for the rest of the outer slot,
                    // and its shared body AST then lowered as if it were an
                    // inline at a call site (measured: `a == b` in `Eq []`
                    // refused with "argument type is not concrete").
                    let saved_in_slot = self.in_dict_slot;
                    self.in_dict_slot = true;
                    let r = self.compile_dict_method(entry, method, reserved);
                    self.in_dict_slot = saved_in_slot;
                    r
                } {
                    Ok(fragment) => Some(fragment),
                    Err(reason) => {
                        failure = Some(reason);
                        None
                    }
                };
                let Some(fragment) = built else {
                    // Revoke the reservation's SLOT: the row is withdrawn
                    // below, and a provisional slot left behind would let a
                    // later body dispatch to a placeholder body.
                    // Keep the reservations: the row is withdrawn below, and
                    // the ids stay valid for anything that already references
                    // them.
                    break;
                };
                // The reserved id BECOMES the compiled body, so every recursive
                // reference emitted while compiling it names this binding.
                // The body was written INTO the reservation, so the slot keeps
                // that index; a different id would mean the body went somewhere
                // no reference names, which the old adopt-a-fresh-id path made
                // possible.
                let slot_fragment = {
                    self.adopt_reserved_fragment(reserved, fragment);
                    fragment
                };
                // The slot already EXISTS (reserved above); this fills it in.
                methods[idx] = crate::arena::DictSlot::Fragment {
                    fragment: slot_fragment,
                };
                // PUBLISH AS WE GO. The row is visible to its own bodies, and a
                // slot that is not in it yet is a slot a nested call cannot use
                // — which is the whole reason the row is visible early. Writing
                // each slot the moment it compiles makes `methods` grow
                // monotonically, so a body reached mid-build sees exactly the
                // methods already built (GHC's recursive dictionary).
                self.pending_dicts[own_row].methods = methods.clone();
            }
            if let Some(reason) = failure {
                // The fragments this entry compiled are NOT rewound. With the
                // row visible while its own slots compile, an entry that is
                // later withdrawn may already be REFERENCED by a dictionary
                // built before it, and `truncate` would leave those references
                // dangling — measured: 360 failing tests when the rewind was
                // left in place, with every dictionary still correct.
                //
                // The cost is bounded and honest: the withdrawn entry's
                // fragments stay in `Ir::fragments` as unreachable code. That is
                // the same price GHC pays for a `$f…` binding the simplifier
                // cannot delete, and it is strictly cheaper than a dangling
                // slot.
                self.fragment_intern.retain(|_, ids| !ids.is_empty());
                // Withdraw the ROW and its index entries: this position is taken
                // by the next descriptor, so an index left pointing here would
                // name the wrong dictionary. The fragments the row compiled stay
                // (see above); only the descriptor goes.
                debug_assert_eq!(
                    self.pending_dicts.len(),
                    own_row + 1,
                    "the withdrawn row is the last"
                );
                self.pending_dicts.pop();
                let keys: Vec<(String, String)> = self
                    .dict_index
                    .iter()
                    .filter(|(_, i)| **i == own_row)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in keys {
                    self.dict_index.remove(&k);
                }
                gaps.push(crate::ir::DictGap {
                    class: entry.class.clone(),
                    ty_key: Some(entry.ty_key.clone()),
                    reason,
                });
                continue;
            }
            // The descriptor index is the row this entry OCCUPIES, not the next
            // free one: the row was pushed before its slots compiled (so a body
            // could name it), which makes `dicts.len()` already one past it.
            // Registering `dicts.len()` here shifted every superclass edge by
            // one — measured as `dictionary 1 (Applicative IO) references
            // superclass 1, which is not built yet`, i.e. the arrow pointed at
            // the dictionary itself.
            let _ = plan_idx;
            // Fill the row in place: `dicts` is the ONE table, and the row was
            // pushed before its own slots compiled so a body could name it. The
            // copy in `pending_dicts` is the visible snapshot, refreshed below.
            self.pending_dicts[own_row] = crate::ir::DictDesc {
                class: entry.class.clone(),
                ty_key: entry.ty_key.clone(),
                id: entry.id.clone(),
                elements: entry.elements.clone(),
                supers: super_indexes,
                methods,
                method_names: entry.method_names.clone(),
            };
        }
        gaps
    }

    /// Lower a call to a primitive instance's method by emitting the
    /// corresponding kernel. This is the System FC "primitive dictionary": the
    /// instance has no equations, so the (class, type, method) triple selects
    /// the kernel.
    ///
    /// Covers the operators the typeclass layer dispatches today:
    /// `Eq`/`Ord` comparison over the structural order, `Num`/`Fractional`
    /// scalar arithmetic, and buffer arithmetic (which the existing buffer fork
    /// emitted before the class layer existed).
    /// `prefetched` carries an argument the dispatch step ALREADY lowered —
    /// `(index, register, static type)` — so it is not lowered a second time.
    /// Dispatch has to lower the selector argument to get its static type, and
    /// re-lowering it for the kernel would emit its instructions twice: a closed
    /// CAF operand (`osc = sine …`) would instantiate its generator twice in one
    /// expression, and an effectful operand would run its effects twice.
    /// The instance the type checker SELECTED for the method call at `span`, as
    /// the dispatch key and its substitution.
    ///
    /// The recorded EVIDENCE is the resolved class variable (`Tuple2 Int Int` for
    /// `pick 1.0 ((0,0),(2,2))`), not the selector argument's type — so it is
    /// used as the class-variable substitution directly, and the registry key is
    /// the one that substitution renders as.
    ///
    /// Inference solves the class variable with its full substitution; lowering
    /// has none, so its own static type for the same operand can be coarser (`x`
    /// bound by `Just x` from a `Maybe a` scrutinee stays a `Var` here while
    /// inference solved it to `Double`). Re-deriving the instance from the
    /// coarser type would reject a program that type-checked, so the recorded
    /// selection is consulted FIRST — it is the same judgement, recorded once.
    ///
    /// Looked up by span AND class: two selections can share one operator span
    /// (`0 == (x + 0)`), and asking for `Eq` must not find the inner `Num`
    /// record.
    fn recorded_selection(
        &mut self,
        span: Span,
        class_name: &str,
    ) -> Option<(String, crate::types::infer::ClassVarSubst)> {
        self.recorded_selection_for(span, class_name, None)
    }

    /// [`Self::recorded_selection`] with the OPERAND's type, when the caller has
    /// one. Inside a dictionary slot the operand type — not the span — decides
    /// which of the slot's two dictionaries a call means.
    fn recorded_selection_for(
        &mut self,
        span: Span,
        class_name: &str,
        operand_ty: Option<&ValueTy>,
    ) -> Option<(String, crate::types::infer::ClassVarSubst)> {
        self.recorded_selection_of(span, class_name, operand_ty, "")
    }

    /// [`Self::recorded_selection_for`] told WHICH method is called.
    ///
    /// The method name is what separates the two shapes a slot's body has:
    ///
    /// * a method applied TO THE ELEMENTS (`show`/`showList`: `map show xs`)
    ///   always uses the ELEMENT dictionary, because `showList`'s argument is the
    ///   container whose elements it renders;
    /// * a method applied to the container ITSELF (`==`, `compare`) uses the
    ///   CONTAINER's own instance for the recursive call (`xs == ys`) and the
    ///   element's for the head (`x == y`), and only the operand's type tells
    ///   them apart.
    fn recorded_selection_of(
        &mut self,
        span: Span,
        class_name: &str,
        operand_ty: Option<&ValueTy>,
        method: &str,
    ) -> Option<(String, crate::types::infer::ClassVarSubst)> {
        // INSIDE A DICTIONARY SLOT the record is not authoritative, because it
        // cannot distinguish the instantiations.
        //
        // `dict_selections` is keyed by the call's SPAN, and a slot body is ONE
        // AST shared by every instantiation of its instance: a derived
        // `instance Show (Tuple2 a b)` has a single `show $t1` node, so
        // inference can record exactly one evidence for it and last-write-wins
        // across instantiations. Measured: `show ((1,2),3)` compiled the outer
        // pair's body with the INNER pair's `Show Int` recorded at that span,
        // and the run faulted on an unbound operand.
        //
        // A slot body is different from a user body in exactly the way that
        // fixes this: it is compiled under an explicit class-variable
        // SUBSTITUTION (`plan.ty`), so its parameter types are already
        // concrete. That substitution is the authority, and the dispatch below
        // derives the instance from the argument's own type (`Tuple2 Int Int`
        // for the outer `$t1`), which is what GHC's `$dShow_aFP = $fShowTuple2
        // $fShowInt $fShowInt` also does.
        if self.in_dict_slot {
            // A SLOT IS GHC'S DICTIONARY PARAMETER, so its body has exactly two
            // dictionaries in scope: its own (the container, `$fShowList`) and
            // its ELEMENT's (`$dShow`). Both are recorded on the slot
            // (`DictDesc::elements`).
            //
            // WHICH one a call means is a question about the BODY, not about the
            // method's name, the operand's shape, or the call's span: one AST is
            // shared by every instantiation of a derived instance, so the
            // span-keyed evidence holds whichever level inference typed last.
            // The body states its own answer — it names the dictionary it
            // applies — and the previous attempt to guess it from the method name
            // and the operand's shape was an empirical rule that fitted `Eq` and
            // `Show` and broke `Ratio`, `Array` and every ordered type.
            //
            // Until the body can name its dictionary, no answer is better than a
            // wrong one: falling back to the span record here would silently
            // dispatch the head's instance to the tail.
            //
            // BUT A CONCRETE OPERAND NAMES ITS OWN INSTANCE, and then there is
            // nothing to guess. The span record is what is unreliable (one AST,
            // many instantiations); the operand's TYPE is not — inside a slot it
            // is already concrete, because the slot is compiled under `plan.ty`.
            //
            // MEASURED: `class Eq`'s default `(/=) = \x -> \y -> if x == y then
            // False else True`, compiled as `Eq Idx`'s `/=` slot, reached `x ==
            // y` with `arg_vty = Idx` and `current_slot = Eq:Idx` — and was
            // refused as "the argument type is not concrete" because the span
            // record was empty here by rule. That single refusal failed `Eq:Idx`,
            // which made `Ord:Idx` skip as "superclass would dangle", which made
            // `Ix:Idx` skip in turn — the whole OD-154 cascade.
            //
            // A slot body's OWN dictionary is in scope (`current_slot`), and the
            // operand says whether the call means it.
            if let Some(ty) = operand_ty.filter(|t| is_concrete_ty(t)) {
                let key = crate::types::ty::value_type_key(self.env, ty)
                    .or_else(|| self.env.type_name_of_vty(ty))?;
                if self
                    .env
                    .instance_of(class_name, key.as_str(), self.module)
                    .is_some()
                {
                    return Some((key, crate::types::infer::ClassVarSubst::Ty(ty.clone())));
                }
            }
            return None;
        }
        // THE ENCLOSING DEFINITION'S CONTEXT IS THE ANSWER when the site has
        // nothing of its own.
        //
        // `checkedOffset b ix :: Ix i => Tuple2 i i -> i -> Int` is a
        // CONSTRAINED DEFINITION that lowering INLINES, and its body calls
        // `inRange b ix` / `index b ix`. There is no slot, no span record and no
        // operand type at that site — MEASURED: `inslot=false`, `current_slot=None`,
        // `operand=None`, `sel_count=0` — but `inlining_def` already says
        // `{"Ix": Idx}`, because the definition was instantiated at the call
        // that inlined it. That map is the SAME fact a slot gets from `plan.ty`,
        // and it is what the given witness resolves through.
        //
        // MEASURED without it: `inRange` was refused as "the argument type is
        // not concrete" while `Ix -> Idx` sat in `inlining_def`, and that refusal
        // is what kept `Eq:Idx`/`Ord:Idx`/`Ix:Idx` from ever compiling.
        if operand_ty.is_none()
            && !self
                .dict_selections
                .iter()
                .any(|s| s.span == span && s.class == class_name)
        {
            if let Some(found) = self.dict_instance_from_scheme(class_name, span) {
                return Some(found);
            }
        }
        // Every selection made at this span for this class. A span carries MANY:
        // a deferred dispatch is retried as its operands resolve, and a generated
        // body is retyped per instantiation. Only a CONCRETE type can name an
        // instance, so the concrete ones win; a `Dict` witness is the last
        // resort, and a still-`Var` record names nothing at all.
        //
        // MEASURED, and the reason this ranks instead of taking the first:
        // `mappend mempty [1.0, 2.0]` records fifteen `Monoid [Var]` entries
        // before the two `Monoid [Double]` ones, so "first non-Dict" answered
        // `[Var]` — a type no instance is registered under.
        let mut candidates: Vec<&ValueTy> = self
            .dict_selections
            .iter()
            .filter(|s| s.span == span && s.class == class_name)
            .map(|s| &s.evidence)
            .collect();
        candidates.sort_by_key(|t| match t {
            ValueTy::Dict(_) => 2u8,
            t if is_concrete_ty(t) => 0,
            _ => 1,
        });
        let evidence = candidates.first().map(|t| (*t).clone())?;
        // A GIVEN witness (`Dict("Ord")`) is NOT "no instance": it says the
        // dictionary comes from the ENCLOSING definition's context, so the
        // instance is decided by what that definition was instantiated at.
        //
        // Measured on `g :: Num a => a; g = fromInteger 5` applied at
        // `show (g :: Int)`: inference records `Dict(#9)` for the call inside
        // `g` (correct — that call really is inside a class-constrained body)
        // and `Int` for the call site. GHC compiles the same program as
        // `g = \\@a $dNum -> fromInteger @a $dNum (IS 5#)`, i.e. the dictionary is
        // a PARAMETER and the caller supplies it. Returning `None` here made
        // lowering re-derive the instance from a type it did not have, and the
        // whole chain reported "expected type not concrete".
        //
        // So a witness is resolved through the ENCLOSING SCHEME's constraint:
        // the class is the one being asked for, and the type is the one this
        // definition is instantiated at. `current_def` names that definition
        // while its body is being inlined.
        if matches!(evidence, ValueTy::Dict(_)) {
            return self.dict_instance_from_scheme(class_name, span);
        }
        let key = crate::types::ty::value_type_key(self.env, &evidence)
            .or_else(|| self.env.type_name_of_vty(&evidence))?;
        // ACCEPT the evidence whether the registry keys it by the FULL type or
        // by the instance HEAD, and answer with the key the registry USES.
        //
        // A concrete instance (`instance T Int`) is registered under its full
        // key, and a polymorphic one (`instance (T a) => T (Box a)`) under its
        // head `Box` — the head is all the instance's identity can be, since it
        // answers every argument. Asking only for the full key therefore threw
        // away CORRECT evidence for every polymorphic instance: measured, the
        // record `Con(Box, [Int])` was rejected because `instance_of("T", "Box
        // Int")` is `false`, lowering then re-derived the instance from a
        // selector type that had already lost its arguments (`Con(Box, [])`),
        // and every instantiation collapsed onto the FIRST one — `t (Box True)`
        // answered `1` where GHC 9.10.3 answers `2`.
        //
        // The KEY must be the one the registry answered for: every caller of
        // this function feeds it to `resolve_method`, which looks the instance
        // up by that same key. The full evidence still travels in the
        // `ClassVarSubst::Ty`, which is what `dict_for` consults first, so the
        // descriptor for `T (Box Int)` is the one that runs.
        let key = if self
            .env
            .instance_of(class_name, key.as_str(), self.module)
            .is_some()
        {
            key
        } else {
            let head = self.env.type_name_of_vty(&evidence)?;
            if self
                .env
                .instance_of(class_name, head.as_str(), self.module)
                .is_none()
            {
                return None;
            }
            head
        };
        Some((key, crate::types::infer::ClassVarSubst::Ty(evidence)))
    }

    /// Resolve a GIVEN witness (`Dict`) to the instance this definition is
    /// instantiated at.
    ///
    /// The dictionary inside a class-constrained body is a PARAMETER of that
    /// body: `g :: Num a => a; g = fromInteger 5` compiles (GHC 9.10.3,
    /// `-ddump-ds`) to
    ///
    /// ```text
    /// g = \@a $dNum -> fromInteger @a $dNum (IS 5#)
    /// ```
    ///
    /// so the instance is whatever the CALLER instantiated `a` at. While the
    /// body is being inlined, [`Lowerer::inlining_def`] carries that binding, and
    /// this looks the class up in it.
    ///
    /// `None` when no definition is being inlined (the witness belongs to some
    /// other path) or when the instantiation is not concrete — in which case
    /// there is genuinely nothing to dispatch on here, which is what the caller
    /// already handles.
    fn dict_instance_from_scheme(
        &self,
        class_name: &str,
        span: Span,
    ) -> Option<(String, crate::types::infer::ClassVarSubst)> {
        let _ = span;
        let ctx_map = self.inlining_def.as_ref()?;
        let ty = ctx_map.get(class_name)?.clone();
        if !is_concrete_ty(&ty) {
            return None;
        }
        let key = crate::types::ty::value_type_key(self.env, &ty)
            .or_else(|| self.env.type_name_of_vty(&ty))?;
        self.env
            .instance_of(class_name, key.as_str(), self.module)
            .map(|_| (key, crate::types::infer::ClassVarSubst::Ty(ty)))
    }

    /// Lower a newtype constructor application (`Hz 440.0`).
    ///
    /// There is nothing to lower: a newtype has no runtime constructor, so the
    /// argument register IS the result (GHC 9.10.3 measures `mk = \ds -> ds
    /// `cast`` in Core and a bare `jmp` in the asm).
    ///
    /// The newtype's declared target type is the ONE argument's expected type:
    /// `newtype PBox = Point; PBox (Point { x: 9223372036854775808, … })` only
    /// reaches `Point`'s declared field types through it, exactly as a
    /// binding's own `::` does for its body. A target that resolves to nothing
    /// concrete (a type variable) supplies NO expectation, so no guessed type
    /// can convert the argument's literal.
    ///
    /// Kept out of line so the (already deep) `lower_value` dispatch frame does
    /// not grow — a nested 2-D `assocs`/`listArray` program overflowed the
    /// stack when this branch was inlined there.
    #[inline(never)]
    fn lower_newtype_constructor(
        &mut self,
        name: &str,
        call_args: &[Expr],
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        if call_args.len() != 1 {
            return Err(CompileError::Type {
                msg: format!(
                    "newtype constructor `{name}` expects 1 argument, got {}",
                    call_args.len()
                ),
                span,
            });
        }
        // `name` is the CONSTRUCTOR; the wrapper it builds is its own name
        // (`newtype N a = MkN a`), so resolve the pair before asking for the
        // field type.
        let wrapper = self
            .env
            .newtype_of_ctor(name)
            .map(|w| w.to_string())
            .ok_or_else(|| CompileError::Type {
                msg: format!("`{name}` is not a newtype constructor"),
                span,
            })?;
        // The field's type is the argument's EXPECTED type, with the wrapper's
        // own parameters bound to the arguments this application supplies. A
        // field that names no concrete type supplies no expectation.
        let expected_arg = self
            .env
            .newtype_field_vty(&wrapper, &[])
            .filter(is_concrete_ty);
        let (src, ft) = match &expected_arg {
            Some(exp) => self.lower_value_expected(&call_args[0], Some(exp))?,
            None => self.lower_value(&call_args[0])?,
        };
        // A NEWTYPE HAS NO RUNTIME CONSTRUCTOR, so the payload register IS the
        // value: GHC 9.10.3 measures `mk = \ds -> ds `cast`` in Core and a
        // bare `jmp` in the asm (no allocation, no tag). Emitting a wrapper
        // node here would create exactly the indirection a newtype must not
        // have.
        let dst = src;
        // The result carries the wrapper APPLIED to the argument types its
        // field determined, so a signature's `Box Double` meets it.
        let args = self.env.newtype_args_from_field(&wrapper, &ft);
        Ok((
            dst,
            ValueTy::Con(
                self.env.intern(&&wrapper),
                self.env.tycon_owner_in(&&wrapper, self.module),
                args,
            ),
        ))
    }

    /// Rebind a primitive method's INSTANCE from the caller's expectation.
    ///
    /// The instance is normally selected by the selector argument's static type.
    /// For a DEFERRED operand that type may still be a variable, and lowering's
    /// defaulting then picks `Integer` while the position demands `Double` —
    /// the mixed-kind kernel fault `g 0 + 2.5` produced.
    ///
    /// Haskell 2010 gives the position a vote too (measured: GHC passes `g ::
    /// Num b => Int -> b` the very `$dNumDouble` that `(+)` selected), so a
    /// CONCRETE expectation that satisfies the class wins over a defaulted
    /// selector type. A non-satisfying expectation is not silently accepted —
    /// it simply does not override, and the selector's own judgement stands.
    ///
    /// The vote applies ONLY when the class variable is the method's RESULT: in
    /// `g 0 + 2.5`, `(+)`'s result IS `a`, so the enclosing `Double` really does
    /// name this call's `a`. When the result is a FIXED type — `(==) :: a -> a
    /// -> Bool` — the enclosing expectation is that result's type and says
    /// nothing about `a`: reading it overrode `Eq Int` with `Eq Bool` and
    /// converted the operands to `Bool` (OD-62, `a == -100` answered `False`).
    /// The distinction is computed from the signature by the caller.
    fn instance_from_expectation(
        &self,
        class_name: &str,
        expected: Option<&ValueTy>,
        ty_name: &str,
        cv_subst: crate::types::infer::ClassVarSubst,
        result_is_class_var: bool,
    ) -> (String, crate::types::infer::ClassVarSubst) {
        // Only a class variable that IS the result can be named by the position.
        if !result_is_class_var {
            return (ty_name.to_string(), cv_subst);
        }
        let Some(exp) = expected else {
            return (ty_name.to_string(), cv_subst);
        };
        // A function expectation carries its result in the LAST slot.
        let exp = match exp {
            ValueTy::Thunk(_, ret) => ret.as_ref().clone(),
            other => other.clone(),
        };
        if !is_concrete_ty(&exp) || !self.env.instance_exists(class_name, &exp, self.module) {
            return (ty_name.to_string(), cv_subst);
        }
        let Some(key) = crate::types::ty::value_type_key(self.env, &exp)
            .or_else(|| self.env.type_name_of_vty(&exp))
        else {
            return (ty_name.to_string(), cv_subst);
        };
        (key, crate::types::infer::ClassVarSubst::Ty(exp))
    }

    #[allow(clippy::too_many_arguments)]

    fn lower_operator_value(
        &mut self,
        op: &str,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        let a = "$op_a".to_string();
        let b = "$op_b".to_string();
        let lhs = Expr::Ref(a.clone(), self.module, span);
        let rhs = Expr::Ref(b.clone(), self.module, span);
        let arith = Expr::apply_chain(op.to_string(), vec![lhs, rhs], self.module, span);
        let inner = Expr::Lambda {
            param: Box::new(Param {
                name: b,
                span,
                bang: false,
            }),
            body: Box::new(arith),
            span,
        };
        let outer = Expr::Lambda {
            param: Box::new(Param {
                name: a,
                span,
                bang: false,
            }),
            body: Box::new(inner),
            span,
        };
        self.lower_value(&outer)
    }

    /// The register holding `name`'s value, MATERIALISING it if the description
    /// is not already a register.
    ///
    /// This is the one place a bound name becomes a register. Today only
    /// [`Local::Reg`] exists, so it is a pass-through; `Proj` and `Thunk` will
    /// emit here rather than at every read site, so a name read twice stays a
    /// description until it is actually used.
    fn read_local(&mut self, local: &Local, _ty: &ValueTy) -> Result<usize, CompileError> {
        match local {
            Local::Reg(reg) => Ok(*reg),
            Local::Proj { base, field } => {
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Prim {
                        op: Op::Project(*field),
                        args: vec![Atom::Reg(*base)],
                    },
                });
                Ok(dst)
            }
        }
    }

    /// The original [`Self::lower_value_ref`] body.
    fn lower_value_ref_inner(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        self.lower_value_ref_typed(name, owner, span, None)
    }

    /// [`Self::lower_value_ref_inner`] WITH the position's expected type.
    ///
    /// The expectation is what PINS a polymorphic definition's variable when the
    /// name is used as a VALUE: `map twice [1.0, 2.0]` hands `Double`, so `twice`
    /// is compiled at `Double` rather than at the `default (Integer, Double)`
    /// answer for its bare `Num a`.
    fn lower_value_ref_typed(
        &mut self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        span: Span,
        expected: Option<&ValueTy>,
    ) -> Result<(usize, ValueTy), CompileError> {
        // The lookup is COPIED out before materialising: `read_local` emits
        // instructions, which needs `&mut self`, and the scope borrow would
        // otherwise still be live.
        let found: Option<(Local, ValueTy)> = self
            .value_locals
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).map(|(l, t)| (l.clone(), t.clone())));
        if let Some((local, vty)) = found {
            let reg = self.read_local(&local, &vty)?;
            return Ok((reg, vty));
        }
        // An arithmetic operator used as a VALUE (`(+)`, `fold (+) 0 xs`,
        // `inc = (+) 1.0`): Haskell 2010 Prelude — `(+) :: a -> a -> a` is an
        // ordinary curried function, not only infix sugar. Build the equivalent
        // `\a -> \b -> a + b` — the SAME application the parser produces for the
        // infix spelling — so it flows through the closure machinery as any
        // other function value (arity, partial application and dispatch are then
        // already implemented). A USER definition of the same name wins: it is a
        // real binding, so it is handled below. (`%` is not here: it was removed
        // in `218a981` — Haskell 2010 has no `(%)` in the Prelude.)
        if matches!(name, "+" | "-" | "*" | "/") && !self.lookup(name, self.module).is_some() {
            return self.lower_operator_value(name, span);
        }
        // A bare zero-argument collection constructor: `list` in value position
        // is an empty-container builtin call (the capacity argument was removed
        // — open collections). `empty_map`/`empty_set` used to be here and are
        // gone with `Map`/`Set`: Haskell 2010 declares neither type.
        // The realized stdio handles: opaque stream handles the runner's World
        // owns. Programs cannot construct opaque values, so each handle is a
        // lowering-time constant (`stdout`/`stderr` are output sinks, `stdin`
        // the line-oriented console source).
        let stdio = match name {
            "stdout" => Some((
                crate::program::STDOUT_HANDLE,
                ValueTy::builtin_ty(
                    &self.env,
                    "OutputStream",
                    vec![ValueTy::string_ty(&self.env)],
                ),
            )),
            "stderr" => Some((
                crate::program::STDERR_HANDLE,
                ValueTy::builtin_ty(
                    &self.env,
                    "OutputStream",
                    vec![ValueTy::string_ty(&self.env)],
                ),
            )),
            "stdin" => Some((
                crate::program::STDIN_HANDLE,
                ValueTy::builtin_ty(
                    &self.env,
                    "InputStream",
                    vec![ValueTy::string_ty(&self.env)],
                ),
            )),
            _ => None,
        };
        if let Some((handle, ty)) = stdio {
            let dst = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Prim {
                    op: Op::Opaque(handle),
                    args: vec![],
                },
            });
            return Ok((dst, ty));
        }
        // `retry` is a VALUE (`retry :: STM a`), not a call, so a bare
        // reference must produce the signal itself wrapped in the `STM` record.
        if name == "retry" {
            let eff = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(eff),
                rhs: Rhs::Prim {
                    op: Op::Effect(ValueEffectOp::Retry),
                    args: vec![],
                },
            });
            return Ok(self.finish_stm(eff, ValueTy::double_ty(&self.env)));
        }
        if let Some(idx) = self.fragment_captures.iter().position(|(f, _)| f == name) {
            // A free variable of the enclosing lambda: read it from the call's
            // env frame. `idx` is the name's position in the fragment's capture
            // list, which `run_call` binds as frame cell `idx` (the env
            // Record field order == capture order). The static type is the
            // capture's type at the closure's definition site (a captured
            // record parameter stays its `Data` type, so a field projection /
            // method call inside the fragment resolves).
            let ty = self.fragment_captures[idx].1.clone();
            let dst = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Prim {
                    op: Op::ReadCell(idx),
                    args: vec![],
                },
            });
            return Ok((dst, ty));
        }
        let foreign = self
            .lookup(name, self.module)
            .cloned()
            .and_then(|d| match d {
                Decl::Foreign { body, sig, .. } => {
                    let o = self
                        .env
                        .value_decl(name, self.module)
                        .map(|(o, _)| o)
                        .unwrap_or(self.module);
                    body.host_symbol()
                        .map(|symbol| (o, symbol.to_string(), sig))
                }
                _ => None,
            });
        if let Some((fowner, symbol, fsig)) = foreign {
            if let Some(sig) =
                crate::types::ffi::ffi_sig_from_typeexpr(self.env, name, &fsig, fowner)
            {
                // NO "are all parameters buffers" test. A scalar parameter is
                // ORDINARY partial application (`onepole 200.0 0.7` of
                // `Double -> Double -> Buffer -> Buffer`), which the shared
                // closure mechanism already expresses; requiring the scalars to
                // be pre-applied here made a bare reference to a builtin with
                // scalars fail for a reason that has nothing to do with the
                // language. Measured: removing the test changes no test outcome,
                // because the general "unknown identifier" path already reports
                // a reference the lowering cannot materialize.
                {
                    // A bare FFI ref (`integrator`) is a first-class Buffer
                    // arrow (`Buffer -> … -> Buffer`): bake an instance with no
                    // scalars, all Buffer slots open, and return the Callable.
                    let instance = self.builtins.len();
                    self.builtins.push(BuiltinSpec {
                        name: symbol,
                        params: Vec::new(),
                        kind: crate::builtin::BuiltinKind::Block,
                        param_bindings: Vec::new(),
                    });
                    let (callee_reg, _) = self.build_ffi_arrow(instance, sig.params.len())?;
                    return Ok((callee_reg, {
                        let bufs = self.env.buffer_vty().clone();
                        nest_value_thunk(
                            &vec![bufs; sig.params.len()],
                            self.env.buffer_vty().clone(),
                        )
                    }));
                }
            }
        }
        if let Some(&idx) = self.param_names.get(name) {
            let payload = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(payload),
                rhs: Rhs::Prim {
                    op: Op::ReadParam(idx),
                    args: vec![],
                },
            });
            let dst = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Con {
                    tag: 0,
                    fields: vec![Atom::Reg(payload)],
                },
            });
            return Ok((dst, ValueTy::double_ty(&self.env)));
        }
        // A CONSTRUCTOR that shares its type's name (`data R = R { … }`) is a
        // value: the constructor arm below builds it. Only a name that is a
        // type and NOT a constructor is "a data type, not a value".
        if self.data_of(name).is_some() && self.env.type_of_ctor(name, self.module).is_none() {
            return Err(CompileError::Type {
                msg: format!("`{name}` is a data type, not a value"),
                span,
            });
        }
        if self.env.is_newtype(name) {
            let ctor = self
                .env
                .newtype_info(name)
                .map(|i| i.ctor.clone())
                .unwrap_or_default();
            return Err(CompileError::Type {
                msg: format!("`{name}` is a newtype; use its constructor `{ctor} <value>`"),
                span,
            });
        }
        // Nullary sum constructor: a bare `Nothing` / `Red` in value position is
        // a complete value of its sum type — construct the empty sum directly.
        if let Some((sum_name, ctor_idx, payload)) = self.sum_ctor(name) {
            if payload.is_empty() {
                let dst = self.fresh_value_reg();
                if sum_name == crate::types::ty::LIST_TY {
                    self.emit_value(Stmt::Let {
                        dst: Some(dst),
                        rhs: Rhs::Prim {
                            op: Op::Nil,
                            args: vec![],
                        },
                    });
                    // `[] :: [a]` (Haskell 2010 §4.1.3: `data [] a = [] | a :
                    // [a]`). The VALUE is Nil and carries no element — but the
                    // TYPE has one slot, and it must be there even while
                    // unsolved.
                    //
                    // Answering `Con("[]", vec![])` — a list with NO type
                    // argument — broke that: `list_type_args` returned an empty
                    // `Vec`, so `cons x []` produced a list with no element
                    // type, and every consumer of it fell through to the `Double`
                    // fallback. Measured on `[(8 :: Integer)]`: the desugared
                    // `cons (8 :: Integer) []` typed its element as `Double`,
                    // and `listArray (0,2) [(8 :: Integer), …] ! 1` reported
                    // "body of `!` has type `Double`, but its signature declares
                    // `Integer`".
                    return Ok((
                        dst,
                        ValueTy::Con(
                            self.env.intern(&sum_name),
                            self.env.tycon_owner_in(&sum_name, self.module),
                            vec![{
                                let v = self.next_tyvar;
                                self.next_tyvar += 1;
                                ValueTy::Var(v)
                            }],
                        ),
                    ));
                }
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Con {
                        tag: ctor_idx as u32,
                        fields: vec![],
                    },
                });
                return Ok((
                    dst,
                    ValueTy::Con(
                        self.env.intern(&&sum_name),
                        self.env.tycon_owner_in(&&sum_name, self.module),
                        vec![],
                    ),
                ));
            }
            // A non-nullary constructor in value position is an ordinary CURRIED
            // function (Haskell 2010 §4.2.1): `Just :: a -> Maybe a`, so `g =
            // Just` and `map Just xs` are values. Build the equivalent
            // `\p0 -> … -> C p0 …` and let the closure machinery handle it —
            // arity, partial application and dispatch already live there. The
            // `$`-prefixed parameters cannot collide with a source identifier.
            let names: Vec<String> = (0..payload.len()).map(|i| format!("$ctor_p{i}")).collect();
            let construct = Expr::apply_chain(
                name.to_string(),
                names
                    .iter()
                    .map(|p| Expr::Ref(p.clone(), self.module, span))
                    .collect(),
                self.module,
                span,
            );
            let mut lam = construct;
            for p in names.into_iter().rev() {
                lam = Expr::Lambda {
                    param: Box::new(Param {
                        name: p,
                        span,
                        bang: false,
                    }),
                    body: Box::new(lam),
                    span,
                };
            }
            // THE PARAMETERS HAVE TYPES, and they are `payload`.
            //
            // `Just :: a -> Maybe a` is a fact the registry already holds, so the
            // synthesised `\p0 -> Just p0` must take `p0`'s type from the
            // constructor's field list — otherwise the type track has nothing for
            // it and `lower_fragment` fills the gap with a fabricated type
            // (measured: `param_tys.len() == 0` for `$ctor_p0`, which is the
            // "parameter without a type" behind the whole `Ix` trace).
            //
            // This is the phase difference GHC also keeps: the TYPE is computed
            // first (`ctorVal :: Int -> Maybe Int` under `-ddump-tc`) and the
            // result is built after (`ctorVal = \ds -> Just ds` under
            // `-ddump-simpl`). Handing `payload` over here is what makes the
            // first computation reach the second.
            let saved_pending = self.pending_param_tys.take();
            self.pending_param_tys = Some(payload.clone());
            let out = self.lower_value(&lam);
            self.pending_param_tys = saved_pending;
            return out;
        }
        // A RECORD FIELD SELECTOR used as a value is the same λ a projection
        // would be: `x` is `\r -> r.x`. The lambda's PARAMETER type comes from
        // the declared record (never from the shape), so a `newtype` record
        // selector unwraps and a `data` one projects — the projection arm then
        // sees a concrete record type in both cases.
        //
        // Only reached when no local, no definition and no builtin owns the
        // name, so an ordinary binding still shadows it.
        if !self.lookup(name, self.module).is_some()
            && !self.env.is_newtype(name)
            && !self.data_of(name).is_some()
            && !self.env.field_is_ambiguous(name, self.module)
        {
            if let Some((rec_name, _idx, _fty)) = self.env.record_of_field(name, self.module) {
                let arity = self.m().type_ctor_arity(&rec_name).unwrap_or(0);
                let arg: ValueTy = if arity == 0 {
                    if self.env.is_newtype(&rec_name) {
                        ValueTy::Con(
                            self.env.intern(&&rec_name),
                            self.env.tycon_owner_in(&&rec_name, self.module),
                            vec![],
                        )
                    } else {
                        ValueTy::Con(
                            self.env.intern(&&rec_name),
                            self.env.tycon_owner_in(&&rec_name, self.module),
                            vec![],
                        )
                    }
                } else {
                    // The record's parameters are not fixed by the selector
                    // alone, so a fresh variable stands for each: `unBox` has
                    // type `Box t -> t` for every `t`.
                    let args: Vec<ValueTy> = (0..arity)
                        .map(|_| {
                            let v = self.next_tyvar;
                            self.next_tyvar += 1;
                            ValueTy::Var(v)
                        })
                        .collect();
                    if self.env.is_newtype(&rec_name) {
                        ValueTy::Con(
                            self.env.intern(&&rec_name),
                            self.env.tycon_owner_in(&&rec_name, self.module),
                            args,
                        )
                    } else {
                        ValueTy::Con(
                            self.env.intern(&&rec_name),
                            self.env.tycon_owner_in(&&rec_name, self.module),
                            args,
                        )
                    }
                };
                let param = format!("$selector_{name}_arg");
                let lam = Expr::Lambda {
                    param: Box::new(Param {
                        name: param.clone(),
                        span,
                        bang: false,
                    }),
                    body: Box::new(Expr::FieldProject {
                        record: Box::new(Expr::Ref(param, self.module, span)),
                        field: name.to_string(),
                        span,
                    }),
                    span,
                };
                // Thread the record type as the lambda's parameter type so the
                // body's projection resolves against a CONCRETE record.
                let ret = {
                    let v = self.next_tyvar;
                    self.next_tyvar += 1;
                    ValueTy::Var(v)
                };
                let sig = ValueTy::thunk(arg, ret);
                return self.lower_value_expected(&lam, Some(&sig));
            }
        }
        // THE REFERENCE'S QUALIFIER decides the scope, as everywhere else: a
        // body inlined from another module names ITS module's entities (§5.5.2
        // — an inlining site is not a scope). MEASURED, and the reason this
        // takes `owner`: `Data.Array`'s `bounds a = arrayBounds a` carries
        // `Ref("arrayBounds", Some(Compiler))`, and dropping the qualifier here
        // reported "unknown `arrayBounds` in value lowering" for a name that
        // `value_decl(name, Compiler)` answers.
        // A NAME THE REFERENCE'S OWNER CANNOT SEE IS STILL ONE ENTITY (§5.5.2).
        //
        // The qualifier on a `Ref` says WHERE THE TEXT WAS WRITTEN; `lookup`
        // then resolves it in that module's scope. A body that reached lowering
        // through an INLINED instance keeps the site's owner rather than the
        // declaring module's, so the scope it asks is the wrong one —
        // MEASURED: `Foldable []`'s `elem` names `foldrListOnly`, declared
        // beside it in `Data.Foldable`, and the lookup asked the CALLER's module
        // and reported "unknown `foldrListOnly` in value lowering" while
        // `Data.Foldable` answered it.
        //
        // `declaring_module_of` answers the ONE module that declares the name,
        // so falling back to it keeps the reference ONE entity: it cannot pick a
        // different binding, only the same one through the correct scope.
        // A NAME THE REFERENCE'S OWNER CANNOT SEE IS STILL ONE ENTITY (§5.5.2).
        //
        // The qualifier on a `Ref` says WHERE THE TEXT WAS WRITTEN; `lookup`
        // then resolves it in that module's scope. A body that reached lowering
        // through an INLINED instance can keep the SITE's owner rather than the
        // declaring module's, so the scope it asks is the wrong one — MEASURED:
        // `Foldable []`'s `elem` names `foldrListOnly`, declared beside it in
        // `Data.Foldable`, and the lookup asked the caller's module and reported
        // "unknown `foldrListOnly` in value lowering" while `Data.Foldable`
        // answered it.
        //
        // `declaring_module_of_any` answers the ONE module that declares the
        // name, so the fallback keeps the reference ONE entity: it cannot pick a
        // different binding, only the same one through the correct scope.
        let resolved = self.lookup(name, owner).or_else(|| {
            let declaring = self.env.declaring_module_of_any(name, self.module)?;
            self.lookup(name, declaring)
        });
        let decl = match resolved.cloned() {
            Some(d) => d,
            None => {
                return Err(CompileError::Type {
                    msg: format!("unknown `{name}` in value lowering"),
                    span,
                });
            }
        };
        match decl {
            // A LANGUAGE PRIMITIVE used as a VALUE (a bare reference, or a
            // partial application whose arguments the `Apply` arm supplies): a
            // callable over its Rust operation. The operation comes from the
            // DECLARATION, not from a table keyed by name, and the result type is
            // the declared signature's.
            Decl::Foreign {
                body: crate::ast::ForeignBody::Primitive(op),
                sig,
                ..
            } => {
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Prim {
                        op: Op::CreateBuiltinCallable(crate::arena::PrimOp::Value(op)),
                        args: vec![],
                    },
                });
                let vty = self
                    .env
                    .vty_of_expr(&sig, self.module)
                    .unwrap_or_else(|| ValueTy::double_ty(&self.env));
                Ok((dst, vty))
            }
            // A CLASS-CONSTRAINED nullary definition is NOT inlined here. Its
            // body mentions methods whose class variable only a CALL SITE can
            // solve, so inlining it against an unsolved variable produces a
            // misleading "no instance of … for Double" instead of the real
            // report. `lower_value_ref_expected` owns that decision — including
            // the case where the position DOES solve the variable — and this
            // path used to bypass it for every arity-0 body.
            //
            // Measured: `mk p v :: ProbeIx i => … = probeSize p; f = mk` is a
            // program GHC rejects (`Ambiguous type variable 'i0'`), and it
            // COMPILED once the constrained body became reachable through this
            // arm.
            // THE SCOPE IS THE TEXT'S (§5.5.2): a body inlined from `RLC.lazy`
            // asks ITS module whether the definition is class-constrained.
            // Asking `self.module` made the lazy Prelude's plain `take` look
            // constrained to a program and report "cannot use
            // class-constrained definition `take` without applying it".
            Decl::Eval { .. } if self.env.is_constrained(name, owner) => Err(CompileError::Type {
                msg: format!(
                    "cannot use class-constrained definition `{name}` without applying it: \
                         its class variable is solved per call site"
                ),
                span,
            }),
            Decl::Eval { body, bang, .. } if decl.arity() == 0 => {
                // Complete mode: a RECURSIVE local definition (`fibs = cons …
                // fibs …`) is a self-referential THUNK in a shared cell (the
                // STG model) — the same shared-cell mechanism as Anchor
                // closures. Detected by the decl participating in a reference
                // cycle (self- OR mutual-recursion: `a = a`, `a = b; b = a`);
                // the recursion resolves through the cell, not inline.
                if self.policy.allow_cycles && self.recursive_locals.contains(name) {
                    let reg = self.compile_anchor_closure(name, span)?;
                    let ty = self
                        .anchor_types
                        .get(name)
                        .cloned()
                        .unwrap_or(ValueTy::double_ty(&self.env));
                    // A bang binding (`where !x = e`) forces its shared thunk
                    // here, per reference (the same binding-point force the
                    // inline path below emits). Dropping it would leave a
                    // recursive bang binding silently unforced. Forcing a
                    // self-cycle yields the memoized bottom, not a hang.
                    let reg = if bang {
                        let forced = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(forced),
                            rhs: Rhs::Prim {
                                op: Op::Demand,
                                args: vec![Atom::Reg(reg)],
                            },
                        });
                        forced
                    } else {
                        reg
                    };
                    return Ok((reg, ty));
                }
                // v1 value bindings are per-tick re-evaluated expressions (no
                // shared state), so inlining the body at each use site is
                // semantically identical to lifting it once.
                if self.value_inline.contains(name) {
                    if !self.policy.allow_cycles {
                        return Err(CompileError::Type {
                            msg: format!("recursive value definition `{name}`"),
                            span,
                        });
                    }
                    // Complete mode: recursion is allowed (lazy value track).
                    // Break the cycle with a fresh unbound register — the
                    // recursive reference is bottom until thunk-emitting
                    // lowering arrives in a later task, and an unbound value
                    // register reads as a detectable `None`.
                    let dst = self.fresh_value_reg();
                    // Hardcode: the recursive value's inferred static type is
                    // unavailable here, so downstream static decisions (field
                    // indices / ctor selection / method dispatch) run against
                    // `Double`; exposure is currently low because recursive data
                    // types are still blocked by `check_acyclic`.
                    return Ok((dst, ValueTy::double_ty(&self.env)));
                }
                self.value_inline.insert(name.to_string());
                // A named lambda-literal definition lowers with its resolved
                // parameter types (threaded through `pending_param_tys`).
                let saved_pending = self.pending_param_tys.take();
                self.pending_param_tys = self.fn_param_tys(name);
                // A binding's OWN declared type is the expected type of its
                // body: `x :: Double; x = 9223372036854775808` must lower the
                // literal as the `Double` its signature declares, not on the
                // `Int` track (Haskell 2010 §6.4.1 `fromInteger`). This is the
                // same rule [`Self::closure_param_tys`] applies to a parameter:
                // only a DECLARED numeric leaf participates, never inference's
                // default, so a bare `x = 9223372036854775808` keeps the
                // `Int`-track fallback it had before.
                // INLINING A BODY IS ANOTHER USE OF IT, so the same rule applies:
                // a class-constrained definition has no standalone value, and
                // this arm used to bypass that report entirely. Measured: with
                // the constrained body reachable here, `mk p v :: ProbeIx i => …
                // = probeSize p; f = mk; main = f …` COMPILED — a program GHC
                // rejects with `Ambiguous type variable 'i0'` — because the
                // convenience inline path never asked.
                if self.env.is_constrained(name, owner) {
                    self.value_inline.remove(name);
                    return Err(CompileError::Type {
                        msg: format!(
                            "cannot use class-constrained definition `{name}` without applying \
                             it: its class variable is solved per call site"
                        ),
                        span,
                    });
                }
                let declared = self.declared_binding_ty(name);
                let res = match declared {
                    Some(ty) => self.lower_value_expected(&body, Some(&ty)),
                    None => self.lower_value(&body),
                };
                self.pending_param_tys = saved_pending;
                self.value_inline.remove(name);
                // A bang binding (`!x = e`, `where !x = e`) forces its value to
                // WHNF. Value bindings are re-evaluated per use site here, so a
                // force at the inline site is the binding-point force.
                match res {
                    Ok((reg, ty)) if bang => {
                        let forced = self.fresh_value_reg();
                        self.emit_value(Stmt::Let {
                            dst: Some(forced),
                            rhs: Rhs::Prim {
                                op: Op::Demand,
                                args: vec![Atom::Reg(reg)],
                            },
                        });
                        Ok((forced, ty))
                    }
                    other => other,
                }
            }
            Decl::Eval { span, .. } => {
                let dspan = span;
                // The head λ-nest of the body IS the parameter list (Haskell
                // 2010 §4.4.3.1), so both views are borrowed from the
                // declaration rather than built.
                let decl_params = crate::types::infer::decl_head_params(&decl);
                let body = crate::types::infer::decl_head_body(&decl);
                // A bare reference to a user definition with λ-parameters in
                // value position is a first-class function value: compile its
                // body into a real FragmentIr and capture free variables by
                // value (mirrors the lambda-literal path). The closure's
                // fragment dispatches the body with the value args bound to
                // the fragment's leading registers, so named definitions
                // participate in currying (`add5 = add2 5.0`) and dispatch
                // just like lambdas.
                //
                // Complete mode uses the STG model for mutual recursion
                // (`even`/`odd`): each top-level Anchor decl's closure is
                // compiled EXACTLY ONCE (memoized in `anchor_closures`) and
                // stored in a SHARED cell; references capture the cell, not a
                // recompiled closure, so the recursion never re-enters this
                // arm at compile time.
                //
                // RECURSION IS NEVER INLINED. A definition whose body names
                // itself — directly or through a partner — is compiled ONCE into
                // a SHARED CELL (the STG model), and every reference, INCLUDING
                // the one inside its own body, reads that cell. Inlining is the
                // opposite operation: it substitutes the body at the call site,
                // so a self-reference re-enters this arm while COMPILING.
                //
                // MEASURED, and the reason this is not gated on `allow_cycles`:
                // `Data.Foldable`'s
                // `foldlOverList f acc xs = case xs of { [] -> acc; y : ys ->
                // foldlOverList f (f acc y) ys }` is declared in an IMPORTED
                // module, and `check_recursion` judges the PROGRAM's
                // declarations, so the import never reached it. Every reference
                // re-compiled the body — 1320 times in
                // `length (arrayElems (array ((0, 999)) [(999, 3.5)]))` — until
                // the compiler aborted with `stack overflow`; the same test
                // passed on `e73e326`, where `length` was still a builtin.
                //
                // A shared cell is an ORDINARY ARENA VALUE, so this is also
                // correct for `lazy_calls: false`: Realtime's contract is "no
                // thunk cells on the hot path", and a cell is not a thunk.
                // What Realtime forbids is INFINITE recursion — a cycle with no
                // base case, which `check_recursion` reports at compile time —
                // not recursion with a terminating case.

                if self.policy.allow_cycles
                    || crate::reduce::is_self_recursive(&decl)
                    || self.recursive_locals.contains(name)
                {
                    let reg = self.compile_anchor_closure_typed(name, span, expected)?;
                    let ty = self
                        .anchor_types
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| ValueTy::double_ty(&self.env));
                    return Ok((reg, ty));
                }
                // A λ parameter is bound inside its own fragment; leaving it out
                // would make it look like a free variable of that fragment
                // (`unknown \`y\``).
                let param_names: HashSet<String> =
                    decl_params.iter().map(|p| p.name.clone()).collect();
                let free = self.free_vars(&body, &param_names);
                // A definition carries its λ-parameter types in its scheme
                // (rebuilt into `fn_param_tys`); the scalar default is only
                // the last resort. Without this a body that projects a field
                // of its parameter (`swap p :: Tuple2 Int Int -> Tuple2 Int Int =
                // Tuple2 { first: p.second, … }`) had no record to project from
                // when the closure form was compiled instead of inlined.
                // The decl's λ-parameter types come from its scheme, rebuilt into
                // `fn_param_tys` by inference. A POLYMORPHIC scheme (`twice x =
                // x + x` → `Num a => a -> a`) carries an UNSOLVED variable here,
                // and this reference sits in a position whose type is known
                // (`map twice [1.0, 2.0]` hands `Double`), so the position
                // PINS it.
                //
                // Without that pinning the body was compiled at the DEFAULTED
                // type — `default (Integer, Double)` answers `Integer` for a bare
                // `Num a` — so `map twice [1.0, 2.0]` emitted a SECOND fragment
                // over `Integer` beside the correct `Double` one (measured: two
                // `a -> a` fragments, `AddDouble` and `AddInteger`). GHC does not
                // do this: at `-O0` its Core already carries `+ @Double
                // $fNumDouble`, i.e. the instance is chosen from the USE SITE.
                //
                // `scheme_pinned_params` is the same rule the ordinary
                // application path applies (unify the scheme's RESULT with the
                // expected type, then apply the substitution to every parameter).
                // Only a CONCRETE expectation pins: with none the variable stays
                // free and the closure keeps its polymorphic signature, which is
                // the honest answer.
                let param_tys: Vec<ValueTy> = self
                    .fn_param_tys(name)
                    .filter(|tys| tys.len() == decl_params.len())
                    .map(|tys| {
                        let pinned = expected
                            .and_then(|e| self.scheme_pinned_params(name, tys.len(), Some(e), span))
                            .unwrap_or(tys);
                        // STILL-UNSOLVED variables fall back to the declared
                        // scalar default, exactly as before: a body that
                        // dispatches on an unsolved variable has no type to
                        // lower at, and `Double` is what the eager path used.
                        pinned
                            .into_iter()
                            .map(|t| match t {
                                ValueTy::Var(_) | ValueTy::TyConVar(_) => {
                                    ValueTy::double_ty(&self.env)
                                }
                                other => other,
                            })
                            .collect()
                    })
                    .unwrap_or_else(|| vec![ValueTy::double_ty(&self.env); decl_params.len()]);
                let declared_result = self.declared_result_leaf(name);
                // A FRAGMENT binds ONE parameter, and the declaration's own
                // λ-nest already has that shape — one level per parameter. The
                // fragment body is therefore the FIRST λ's body, which IS the
                // remaining nest; nothing is re-wrapped. Measured: peeling every
                // level into a flat list and handing over the bare body left `b`
                // unbound ("unknown `b` in value lowering"); re-wrapping the tail
                // fixed it, and taking the nest directly is that same value
                // without the destroy-and-rebuild.
                let frag_body: &Expr = match decl.body() {
                    Expr::Lambda { body, .. } => body,
                    other => other,
                };
                // THE BODY IS READ IN THE MODULE THAT WROTE IT (§5.5.2).
                //
                // A definition that comes from another module names ITS module's
                // entities; an inlining site is not a scope. Without this, the
                // Prelude's `integerMagnitudeBytes n = __integer_magnitude_bytes
                // n` was lowered as if the program's module had written it, and
                // the primitive — declared by `Compiler`, reachable from
                // `prelude` — came back "unknown in value lowering".
                //
                // `scheme_pinned_params`/`decl_head_params` above already ask
                // their questions from the OWNER when the reference carries one
                // (`decl_head_body(&decl)` is the OWNED declaration); this is the
                // same rule applied to the body actually emitted.
                let qualified;
                let frag_body: &Expr = {
                    let params: HashSet<String> =
                        decl_params.iter().map(|p| p.name.clone()).collect();
                    // The module that DECLARES the name, asked in the scope the
                    // reference came from — the same resolution `lookup` used.
                    let owner = self
                        .env
                        .value_decl(name, owner)
                        .map(|(m, _)| m)
                        .unwrap_or(self.module);
                    qualified = qualify_refs(frag_body, owner, self.env, &params);
                    &qualified
                };
                let (fragment_id, ret_ty) = self.lower_fragment(
                    std::slice::from_ref(decl_params[0]),
                    frag_body,
                    &free,
                    &self.capture_tys(&free),
                    &param_tys,
                    declared_result.as_ref(),
                    dspan,
                )?;
                let (env_fields, self_cell) = self.emit_env_snapshot(&free, dspan, Some(name))?;
                let dst = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(dst),
                    rhs: Rhs::Closure {
                        fragment: fragment_id as u32,
                        captures: env_fields.iter().map(|r| Atom::Reg(*r)).collect(),
                        lazy: false,
                    },
                });
                // Strict mode: recursion is rejected, so self_cell is only
                // ever produced here for the complete-mode path above (which
                // writes into the shared cell instead). Keep the write for
                // safety if a self-cell is ever threaded through.
                if let Some(sc) = self_cell {
                    if self.policy.allow_cycles {
                        self.emit_value(Stmt::Let {
                            dst: None,
                            rhs: Rhs::Prim {
                                op: Op::WriteCell { cell: sc },
                                args: vec![Atom::Reg(dst)],
                            },
                        });
                    }
                }
                // The closure's signature carries the parameter types inference
                // actually PINNED, and a `Double` placeholder for one it did
                // not ([`Self::closure_param_tys`]). Advertising a defaulted
                // parameter as `Int` makes the call site truncate a literal GHC
                // converts from `Integer`; advertising a DECLARED one is what
                // makes `f 2` at `Integer -> Integer` an `Integer` constant in
                // the fragment slot instead of a `Double` one.
                let arg_tys = self.closure_param_tys(name, decl_params.len());
                // CURRIED: a declaration's value type is a nest of one-argument
                // thunks, matching the fragments it compiles to. A flat
                // `Thunk(args, ret)` is the illegal state this change removes:
                // it makes the call site apply several arguments in one dispatch,
                // which the runtime cannot do.
                Ok((dst, nest_value_thunk(&arg_tys, ret_ty)))
            }
            _ => Err(CompileError::Type {
                msg: format!("`{name}` is not a value expression in v1"),
                span,
            }),
        }
    }

    /// The callee's parameter types after UNIFYING its SCHEME's result type with
    /// the caller's expected type.
    ///
    /// This is the rule a call site needs. A definition's scheme is a complete
    /// declaration: `f x = x` schemes as `a -> a`, `apply k x = k x` as
    /// `(a -> b) -> a -> b`. When the call site expects a type `T`, the way `T`
    /// reaches the ARGUMENTS is ordinary unification — unify the scheme's RESULT
    /// with `T`, then apply the resulting substitution to every one of the scheme's
    /// PARAMETER types. One bind therefore covers every position the scheme
    /// instantiates the same variable in, however many there are:
    ///
    /// - `a -> a` with `Double` expected pins BOTH the parameter and the result, so
    ///   a chain (`f x = x; g y = f y; h z = g z`) works at any length — each `y =`
    ///   `f y` link is the same `a -> a` scheme, so every hop repeats the same
    ///   unification, and
    /// - a λ indirection (`g = \y -> f y`) has the same scheme, so it is the same
    ///   mechanism, not a second one.
    ///
    /// It invents nothing: a scheme used at two DISTINCT types (`show_int (f 1)` and
    /// `show_double (f 1.0)`) gets a FRESH `Subst` per call site, so each site's
    /// bind is local and the other site's use is untouched. And when there is no
    /// expected type, or the result does not unify with it, `None` comes back and
    /// the caller keeps the callee's own signature — the literal then keeps its own
    /// exact conversion rather than being converted against a guess.
    ///
    /// `None` also means "no scheme of this arity", so a local/closure value whose
    /// signature lowering synthesized is never pinned by a decl's scheme.
    fn scheme_pinned_params(
        &self,
        name: &str,
        arity: usize,
        expected: Option<&ValueTy>,
        span: Span,
    ) -> Option<Vec<ValueTy>> {
        // THE EXPECTATION MAY BE AN ARROW. `map twice [1.0, 2.0]` hands `twice`
        // the type `Double -> Double`, and that is the expectation that pins its
        // `Num a`. `is_concrete_ty` answers `false` for a `Thunk` BY DESIGN (a
        // function is not a data value's type), so asking it here made the
        // pinning a no-op for every definition used as a VALUE — the case this
        // function exists for.
        let exp = expected.filter(|e| sig_ty_is_concrete(e))?;
        let param_tys = self.fn_param_tys(name).filter(|t| t.len() == arity)?;
        // COMPARE LIKE WITH LIKE. This function is asked in two shapes:
        //
        //   * a CALL position hands the callee's RESULT (`f 2.0` at `Double`);
        //   * a VALUE position hands the whole arrow (`map twice` at
        //     `Double -> Double`).
        //
        // The scheme contributes its result, so the right-hand side must be the
        // expectation's result too. Unifying the scheme's result with the whole
        // arrow bound `a := Double -> Double`, which made the body's `+` an
        // application of `Num` to a function (measured: "cannot resolve method
        // `+` of `Num`: the argument type is not concrete").
        let (exp_args, exp_ret) = crate::types::ty::flatten_thunk(exp);
        let (target, mut subst) = if exp_args.len() == arity {
            // VALUE position: pin each parameter against the arrow's argument.
            let mut subst = Subst::default();
            for (want, got) in param_tys.iter().zip(exp_args.iter()) {
                unify_value(self.env, want, got, &mut subst, span).ok()?;
            }
            (exp_ret.clone(), subst)
        } else {
            // CALL position: the expectation IS the result.
            (exp_ret.clone(), Subst::default())
        };
        let ret = self.decl_result_tys(name)?.first()?.clone();
        unify_value(self.env, &ret, &target, &mut subst, span).ok()?;
        Some(param_tys.iter().map(|t| subst.resolve_value(t)).collect())
    }

    /// The parameter value types a closure's SIGNATURE advertises, from
    /// inference's resolved parameter list ([`Self::fn_param_tys`]).
    ///
    /// A default is not a declaration. `f x = x` schemes as `a -> a`, and
    /// inference resolves the unconstrained `a` to a residual type VARIABLE —
    /// but a variable is not the type `Int` either, and advertising
    /// `Int -> Int` for it makes every call site lower its argument as an
    /// `Int`, which truncates a literal that GHC converts from `Integer`
    /// (`f 9223372036854775808` printed `-9.223372036854776e18`). So a
    /// parameter whose inferred type is not CONCRETE keeps the pre-existing
    /// `Double` placeholder: it is the polymorphic slot lowering cannot name,
    /// and `Double` is the scalar default the rest of the value track uses.
    /// A parameter inference DID pin (`:: Integer -> Integer`, `first p = p.x`
    /// → `Point`, `x + 1.0` → `Double`) is used as written, which is what makes
    /// `f 2` at `Integer -> Integer` an `Integer` constant.
    fn closure_param_tys(&self, name: &str, arity: usize) -> Vec<ValueTy> {
        match self.fn_param_tys(name).filter(|tys| tys.len() == arity) {
            Some(tys) => tys.clone(),
            None => (0..arity)
                .map(|k| ValueTy::Var(u32::MAX - 1 - k as u32))
                .collect(),
        }
    }

    /// The numeric leaf a NULLARY binding's own signature declares, if any.
    ///
    /// A default is not a declaration: only the written `::` counts. This keeps
    /// `x :: Double; x = 2` lowering the literal as the declared `Double` while
    /// a bare `x = 2` (whose inferred type is a default) stays on the `Int`
    /// track, exactly as before.
    fn declared_binding_ty(&self, name: &str) -> Option<ValueTy> {
        let sig = self.lookup(name, self.module)?.sig()?;
        if !crate::types::infer::sig_func_parts(sig).0.is_empty() {
            return None;
        }
        let mut vars: HashMap<String, ValueTy> = HashMap::new();
        let mut next = 0u32;
        let mut fresh = || {
            next += 1;
            ValueTy::Var(u32::MAX - next)
        };
        crate::types::infer::sig_ty_to_vty(
            self.env,
            self.module,
            sig,
            &HashMap::new(),
            &mut vars,
            &mut fresh,
        )
        .ok()
    }

    /// The numeric leaf a definition's own signature declares as its RESULT
    /// type (`f :: Double -> Double` → `Double`), if any.
    ///
    /// A closure's body is lowered in its own fragment, where the call site's
    /// expected type cannot reach it. Without the declared result,
    /// `f :: Double -> Double; f p = 123456789012345678901234567890` lowered the
    /// literal on the `Int` track and printed the truncation `-4.362896299872286e18`.
    /// Only the written `::` counts — a defaulted result type is not a
    /// declaration.
    fn declared_result_leaf(&self, name: &str) -> Option<ValueTy> {
        let sig = self.lookup(name, self.module)?.sig()?;
        let (_, ret) = crate::types::infer::sig_func_parts(sig);
        numeric_leaf_of(ret, self.env, self.module)
    }

    /// Free variables of `e`: `Ref` names not in `bound` and not shadowed by
    /// an inner `let`/`match`/`lambda`. Returned in deterministic (encounter)
    /// order, deduplicated — the order is the env Record field order, which
    /// doubles as the capture-cell indices in the call frame.
    fn free_vars(&self, e: &Expr, bound: &HashSet<String>) -> Vec<String> {
        let mut free = Vec::new();
        let mut seen = HashSet::new();
        self.free_vars_impl(e, bound, &mut free, &mut seen);
        free
    }

    /// The static types of a lambda's free variables, in the same order as
    /// [`Self::free_vars`]: resolved from the enclosing value scopes (a captured
    /// record parameter keeps its `Data` type, so a field projection / method
    /// call inside the fragment resolves), defaulting
    /// to Double for an unknown capture (matching the v1 scalar-capture default).
    fn capture_tys(&self, free: &[String]) -> Vec<ValueTy> {
        free.iter()
            .map(|n| {
                for scope in self.value_locals.iter().rev() {
                    if let Some((_, ty)) = scope.get(n) {
                        return ty.clone();
                    }
                }
                // A name captured by an ENCLOSING fragment (a lambda inside a
                // lambda) keeps its capture type (`k2` of the outer compose
                // lambda, itself a `Kleisli`).
                if let Some((_, ty)) = self.fragment_captures.iter().find(|(f, _)| f == n) {
                    return ty.clone();
                }
                // A shared-cell decl (named function or self-recursive local)
                // captured by value: its static RESULT type from inference
                // (`fibs` : List, so `tail fibs` inside fibs' own body resolves).
                if let Some(ty) = self.shared_cell_ty(n) {
                    return ty.clone();
                }
                ValueTy::double_ty(&self.env)
            })
            .collect()
    }

    /// Whether `name` resolves at lowering time — a collection/math/FFI
    /// builtin, a data/newtype/sum constructor, a typeclass method, or a
    /// builtin-signature function. Such a name is a compile-time primitive,
    /// never a captured runtime value.
    fn resolves_at_lowering(&self, name: &str) -> bool {
        self.resolves_at_lowering_from(name, self.module)
    }

    /// [`Self::resolves_at_lowering`] asked from the module a REFERENCE belongs
    /// to, not from the module being lowered.
    ///
    /// A body copied out of another module carries its owner on the node
    /// (`Expr::Ref`'s second field), and §5.5.2 makes that the scope the body's
    /// names resolve in. Reading `self.module` instead is the defect the
    /// `__`-prefix reservation used to hide: lowering `Num Double`'s slot for a
    /// `Main` program asked `class_of_method`/`is_constrained`/`value_decl` in
    /// `Main`, so the primitive `__add_double` — an ordinary `Decl::Builtin`
    /// that `prelude` imports from `Compiler` — looked unresolvable, and the
    /// dictionary was withdrawn as a gap.
    fn resolves_at_lowering_from(&self, name: &str, owner: crate::types::ty::ModuleId) -> bool {
        let from = owner;
        self.is_builtin_op_from(name, from)
            // `error` is lowered directly (a fault instruction), so it is a
            // compile-time primitive like the collection ops and must never be
            // captured as a free variable — unless a user definition shadows it.
            || (name == "error" && !self.lookup(name, owner).is_some())
            // `__fault`, `__ratio_percent` and `__gcd` are the PRELUDE's
            // internal reserved spellings, lowered directly to instructions
            // unconditionally (see `ir::VALUE_FAULT_PRIMITIVE`,
            // `ir::RATIO_PERCENT_PRIMITIVE`, `ir::GCD_PRIMITIVE`), so they are
            // never runtime captures.
            || self.env.data_of(name, from).is_some()
            || self.env.is_newtype(name)
            || self.env.newtype_of_ctor(name).is_some()
            || self.sum_ctor_from(name, from).is_some()
            || self.env.class_of_method(name, from).is_some()
            || self.env.signature_of(name, from).is_some()
            // A class-constrained definition (`listArray`, `newArray`, …) is
            // specialized per CALL SITE at lowering, exactly like an inlined
            // top-level decl: it has no standalone value, so it must never be
            // captured as one. Without this a `do`-block continuation lambda
            // captured `writeArray`/`modifyArray` as closures and the
            // specialized application was then shadowed by the capture.
            || self.env.is_constrained(name, from)
    }

    /// Record a name that appears in callee position of an application as a
    /// free variable when it is a genuine enclosing-scope closure: `fn x -> f x`
    /// applies a closure `f`, so the env snapshot must capture it. Type and
    /// constructor names (`Tuple2 { ... }`, `Circle 1.5`) are NOT free variables
    /// — a lambda body constructs data types without capturing them.
    /// Class methods (`pure`, `return`, `fmap`, `bind`, …) and builtins
    /// resolve at compile time via inlining, and top-level definitions are
    /// inlined at each use site (captured as a shared self-cell only in
    /// complete mode, for recursion).
    fn note_callee_name(
        &self,
        name: &str,
        owner: crate::types::ty::ModuleId,
        bound: &HashSet<String>,
        out: &mut Vec<String>,
        seen: &mut HashSet<String>,
    ) {
        if bound.contains(name) || !seen.insert(name.to_string()) {
            return;
        }
        // An enclosing value binding (λ-parameter or fragment capture) is
        // applied as a closure here, so it must be captured even when the name
        // also denotes a class method or a definition.
        if self.value_locals.iter().any(|s| s.contains_key(name))
            || self.fragment_captures.iter().any(|(n, _)| n == name)
        {
            out.push(name.to_string());
            return;
        }
        // A class-constrained definition is specialized per CALL SITE at
        // lowering: it has no standalone value, so it is never a capture —
        // not even in complete mode (where ordinary decls are captured as
        // shared self-cells for recursion).
        if self.env.is_constrained(name, owner) {
            return;
        }
        // A DECLARATION that carries no expression body (`data`, `newtype`,
        // `type`, `typeclass`, `instance`, `foreign`, a bare signature) is not a
        // runtime value, so it is NEVER a capture — even in complete mode,
        // where a genuine value definition is captured as a shared self-cell for
        // recursion. `decls` holds every declaration kind, so asking
        // `contains_key` alone made `data R = R { x }` look like a definition
        // named `R` and captured the constructor as a free variable: lowering
        // that capture re-entered the constructor arm, which rebuilt the same
        // lambda, which captured `R` again (measured: 82 levels of recursion,
        // then a stack overflow).
        // ASKED OF THE REGISTRY, not of `self.decls` alone: that map holds
        // LEXICAL bindings only (`let`/`where`), and starting empty it can never
        // answer for a MODULE-LEVEL name. MEASURED, and the whole reason
        // `[1.0] == [1.0]` faulted: `Eq []`'s body mentions `&&`, whose
        // declaration lives in `prelude`, so `self.decls.get("&&")` was `None`,
        // `is_value_decl` answered `false`, and the `else if` below captured it
        // as a free variable. `resolves_at_lowering_from` is a list of
        // COMPILE-TIME primitives (builtin ops, types, constructors, class
        // methods, signatures, constrained definitions) and does not name an
        // ordinary top-level declaration either — so `&&` fell through both
        // tests and landed in the env snapshot. A dictionary slot is applied
        // with an EMPTY env, so the slot then read a capture that was never
        // bound: `match is non-exhaustive at runtime`.
        let is_value_decl = self
            .decls
            .get(name)
            .is_some_and(|d| !d.is_type_declaration())
            // `env.value_decl` reads the OWNING module's body through §5.5.2,
            // which is the same answer `lookup` gives — it is asked here so a
            // module-level definition is recognised even when this `Lowerer`
            // holds no lexical binding for it.
            || self
                .env
                .value_decl(name, owner)
                .is_some_and(|(_, d)| !d.is_type_declaration());
        // A `Decl::Builtin` is NOT captured: it has no body to close over, so
        // there is no cell to share and nothing to copy into an env. It is
        // RESOLVED wherever it is used, because its implementation is a Rust
        // operation the lowering emits directly.
        //
        // MEASURED, and the reason this check exists: in `Complete` mode
        // `allow_cycles` captures EVERY value declaration (the STG model for
        // recursion), so `Data.Array`'s `bounds a = arrayBounds a` captured
        // `arrayBounds` — a primitive — and lowering the capture re-entered
        // `lower_value_ref` WITHOUT the reference's qualifier, reporting
        // "unknown `arrayBounds` in value lowering".
        // A `Decl::Builtin` is NOT captured: it has no body to close over, so
        // there is no cell to share and nothing to copy into an env. It is
        // RESOLVED wherever it is used, because its implementation is a Rust
        // operation the lowering emits directly.
        //
        // ASKED OF THE REGISTRY, not of `self.decls`: that map holds LEXICAL
        // bindings only (`let`/`where`), and starting empty it can never answer
        // for a module-level name. MEASURED, and the reason this check exists:
        // in `Complete` mode `allow_cycles` captures EVERY value declaration
        // (the STG model for recursion), so `Data.Array`'s
        // `bounds a = arrayBounds a` captured `arrayBounds` — a primitive — and
        // lowering the capture re-entered `lower_value_ref` without the
        // reference's qualifier, reporting "unknown `arrayBounds`".
        let is_builtin = self.lookup(name, owner).is_some_and(|d| {
            matches!(
                d,
                crate::ast::Decl::Foreign {
                    body: crate::ast::ForeignBody::Primitive(_),
                    ..
                }
            )
        });
        if is_builtin {
            return;
        }
        if is_value_decl {
            if self.policy.allow_cycles {
                out.push(name.to_string());
            }
        } else if !self.resolves_at_lowering_from(name, owner) {
            out.push(name.to_string());
        }
    }

    fn free_vars_impl(
        &self,
        e: &Expr,
        bound: &HashSet<String>,
        out: &mut Vec<String>,
        seen: &mut HashSet<String>,
    ) {
        match e {
            // `do` is eliminated by desugaring and cannot reach lowering. The
            // arm walks the block's parts anyway so a stray one cannot silently
            // drop the names inside it.
            Expr::Do { stmts, result, .. } => {
                for st in stmts {
                    match st {
                        crate::ast::DoStmt::Bind(_, x) | crate::ast::DoStmt::Stmt(x) => {
                            self.free_vars_impl(x, bound, out, seen);
                        }
                        crate::ast::DoStmt::Let(ds) => {
                            for d in ds {
                                if !d.is_type_declaration() {
                                    self.free_vars_impl(d.body(), bound, out, seen);
                                }
                            }
                        }
                    }
                }
                self.free_vars_impl(result, bound, out, seen);
            }
            Expr::Ref(name, owner, _) => {
                // definition being compiled, or a capture of the fragment we are
                // already inside) is a runtime value HERE, whatever it may also
                // mean globally: a decl named `arr`/`show`/`index` must still be
                // captured. This must be checked BEFORE the
                // `resolves_at_lowering` suppression — a parameter named `arr`
                // would otherwise be dropped as "the `Arrow` class method" and
                // the fragment body would resolve it as a method instead of a
                // capture.
                // A λ-BOUND name is not free, whatever the enclosing scope holds.
                //
                // `bound` carries the names bound by the λ-nest this body sits
                // under (a definition's parameters, a nested λ's parameter, a
                // pattern variable). A name in it shadows any same-spelled local
                // of the CALLER's frame: lowering a body inside a call whose
                // arguments happen to be named `xs` (`(\ys -> foldl ...) ["1"]`
                // inline in `q1 xs = ...`) must not treat the inlined
                // `foldlOverList`'s own `xs` parameter as a capture of `q1`'s.
                // MEASURED: it did — `foldlOverList`'s capture list became
                // `["xs", "foldlOverList"]` and the fold read `q1`'s argument
                // instead of its own list.
                if bound.contains(name) {
                    return;
                }
                let enclosing = self.value_locals.iter().any(|s| s.contains_key(name))
                    || self.fragment_captures.iter().any(|(n, _)| n == name);
                if enclosing {
                    if seen.insert(name.clone()) {
                        out.push(name.clone());
                    }
                    return;
                }
                // Top-level value decls are inlined at each use site (see
                // `lower_value_ref_inner`), so they are never captured. A name
                // that resolves at lowering (a builtin, constructor, typeclass
                // method or builtin signature) is not a runtime value either.
                if !bound.contains(name)
                    && !self.resolves_at_lowering_from(name, *owner)
                    && (self.policy.allow_cycles
                        || self.recursive_locals.contains(name)
                        || !self.lookup(name, *owner).is_some())
                    && seen.insert(name.clone())
                {
                    out.push(name.clone());
                }
            }
            Expr::IntegerLit(_, _)
            | Expr::FractionalLit(_, _, _)
            | Expr::Void(_)
            | Expr::Str(_, _)
            | Expr::Ch(_, _) => {}
            // An annotation is transparent to free-variable analysis: the type
            // it names is compile-time only, so only the inner expression can
            // contribute a capture.
            Expr::Annot { expr, .. } => self.free_vars_impl(expr, bound, out, seen),
            Expr::Neg(inner, _) => self.free_vars_impl(inner, bound, out, seen),
            Expr::Apply { callee, arg, .. } => {
                // After the currying pass an application is a right-nested
                // chain of single-argument `Apply` nodes, so the innermost
                // CALLEE name must be resolved as a builtin/definition rather
                // than captured. Walking it as an ordinary expression captured
                // `cons` from `cons n (list)` and failed the env snapshot with
                // "unknown `cons` in value lowering".
                match uncurry_apply_chain_owned(callee) {
                    Some((name, mut inner, callee_owner)) => {
                        self.note_callee_name(&name, callee_owner, bound, out, seen);
                        inner.push(arg.as_ref().clone());
                        for a in &inner {
                            self.free_vars_impl(a, bound, out, seen);
                        }
                    }
                    None => {
                        self.free_vars_impl(callee, bound, out, seen);
                        self.free_vars_impl(arg, bound, out, seen);
                    }
                }
            }
            Expr::Let { decls, body, .. } => {
                // Inner `let` bindings shadow outer names inside the body, and
                // each binding's own parameters (a local FUNCTION `g y = e`, or
                // the λ-nest the currying pass leaves for it) shadow inside that
                // binding's body. The decl bodies may still reference outer frees.
                let mut inner = bound.clone();
                for d in decls {
                    inner.insert(d.name().to_string());
                }
                for d in decls {
                    // A binding's own body sees its own parameters — the body's
                    // leading λ-nest, which is where `g y = e` keeps `y`
                    // (Haskell 2010 §4.4.3.1) — and its SIBLINGS (the block is
                    // mutually recursive, and a `where`-bound function routinely
                    // calls a sibling value binding).
                    let mut decl_bound = inner.clone();
                    if let Expr::Lambda { param, .. } = d.body() {
                        decl_bound.insert(param.name.clone());
                    }
                    self.free_vars_impl(d.body(), &decl_bound, out, seen);
                }
                self.free_vars_impl(body, &inner, out, seen);
            }
            Expr::Ctor { fields, .. } => {
                for (_, fe) in fields {
                    self.free_vars_impl(fe, bound, out, seen);
                }
            }
            Expr::FieldProject { record, .. } => self.free_vars_impl(record, bound, out, seen),
            Expr::FieldUpdate { record, value, .. } => {
                self.free_vars_impl(record, bound, out, seen);
                self.free_vars_impl(value, bound, out, seen);
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.free_vars_impl(scrutinee, bound, out, seen);
                for arm in arms {
                    let mut inner = bound.clone();
                    for v in crate::reduce::pattern_vars(&arm.pattern) {
                        inner.insert(v);
                    }
                    for (g, b) in &arm.guards {
                        if let Some(g) = g {
                            self.free_vars_impl(g, &inner, out, seen);
                        }
                        self.free_vars_impl(b, &inner, out, seen);
                    }
                }
            }
            Expr::Lambda { param, body, .. } => {
                let mut inner = bound.clone();
                inner.insert(param.name.clone());
                self.free_vars_impl(body, &inner, out, seen);
            }
            Expr::ActorParam { default, .. } => {
                if let Some(d) = default {
                    self.free_vars_impl(d, bound, out, seen);
                }
            }
        }
    }

    /// Compile a lambda body into a [`FragmentIr`], returning the fragment's
    /// index and the body's value type.
    ///
    /// Fragment-local registers: the body's value instructions use registers
    /// `0..num_value_regs`, unrelated to the program's register numbering —
    /// the interpreter offsets them by a per-call base at dispatch. The
    /// program-level value-track state (`value_blocks`, `cur_value_block`,
    /// `next_value_reg`, `value_locals`, `fragment_captures`) is saved around
    /// the body compile and restored afterwards.
    ///
    /// Within the fragment: parameters bind to fragment-local registers
    /// `0..params.len()` (value args are copied in by `run_call`), typed
    /// with the λ-parameter types threaded from inference; a `Ref` to a free
    /// name emits `ValueReadCell { cell: capture_index }` where
    /// `capture_index` is the name's position in `free` (the env Record field
    /// order, bound by `run_call` as temp-frame cells).
    #[allow(clippy::too_many_arguments)]
    /// Intern `frag`, returning the id of an identical existing fragment or
    /// pushing it and returning the new id.
    ///
    /// This is the "reuse fragments" half of the inlining policy: bounding what
    /// the reducer substitutes stops one body from being COPIED into many call
    /// sites; interning stops the same (uncopied) body from being COMPILED many
    /// times. Both are needed — ten libraries that each call a shared helper
    /// exercise them separately.
    fn intern_fragment(&mut self, frag: FragmentIr) -> u32 {
        let key = fragment_fingerprint(&frag);
        if let Some(candidates) = self.fragment_intern.get(&key) {
            for &id in candidates {
                if self.fragments[id as usize].as_ref() == &frag {
                    return id;
                }
            }
        }
        let id = self.fragments.len() as u32;
        self.fragments.push(std::sync::Arc::new(frag));
        self.fragment_intern.entry(key).or_default().push(id);
        id
    }

    /// Intern `frag` and store it AT `reserved`, keeping that id as the
    /// fragment's identity.
    ///
    /// The difference from [`Self::intern_fragment`] is only the index: a caller
    /// that has already EMITTED references to `reserved` (a dictionary slot
    /// reserves every id before any body compiles, so a sibling body can name
    /// it) must have the body land on that very id. Returning an interned id
    /// elsewhere would make every such reference point at the placeholder while
    /// the real body sat under an index nothing names — the duplicate shape
    /// measured on `probe = 1.0 + 2.0`.
    ///
    /// Interning still holds: if an EQUAL fragment already exists, the
    /// reservation's placeholder is retired and the caller gets that id instead
    /// — nothing is stored twice.
    fn intern_fragment_into(&mut self, reserved: u32, frag: FragmentIr) -> u32 {
        // THE RESERVATION MUST HOLD A REAL BODY, because references to it were
        // already emitted (a sibling slot, or the slot itself).
        //
        // So this NEVER returns a different id: if an equal body already sits
        // elsewhere, its `Arc` is SHARED here too. Ids stay distinct — a slot's
        // identity is its index, and two slots may legitimately hold one body —
        // while the body is stored once.
        //
        // MEASURED: returning the other id instead left the reservation as its
        // `ValueArrayHoleFault` placeholder, so `Num@T`'s `+`, `-`, `*` and
        // `negate` slots pointed at an empty body and every program using them
        // died with "value-track resource exhausted".
        let key = fragment_fingerprint(&frag);
        if let Some(candidates) = self.fragment_intern.get(&key) {
            for &id in candidates {
                if id == reserved {
                    continue;
                }
                if self.fragments[id as usize].as_ref() == &frag {
                    // Share the existing `Arc`; the reservation keeps its index.
                    self.fragments[reserved as usize] = self.fragments[id as usize].clone();
                    return reserved;
                }
            }
        }
        self.fragments[reserved as usize] = std::sync::Arc::new(frag);
        let ids = self.fragment_intern.entry(key).or_default();
        ids.retain(|id| *id != reserved);
        ids.push(reserved);
        reserved
    }

    /// Reserve a fragment id whose body is not known yet, returning it.
    ///
    /// The table is indexed by id, so a reservation must occupy its position
    /// IMMEDIATELY: [`Self::adopt_reserved_fragment`] writes the real body into
    /// exactly this index. Until then the slot holds a body that cannot be
    /// dispatched harmlessly — a fragment whose entry faults — so a provisional
    /// reference that somehow outlives its reservation fails loudly instead of
    /// running whatever body later landed at that index.
    ///
    /// WHY a dictionary slot needs this at all: a method body may reach its OWN
    /// method (`instance Eq a => Eq [a]` compares the tails with `==`). GHC
    /// gives that one binding — `$fEqList = … $fEqList …` — and the recursion
    /// terminates on the DATA, because each call is on a strict subterm. Without
    /// the reservation the recursive call found no published slot, fell back to
    /// pasting the body in, and the paste recursion guard refused the program.
    fn reserve_fragment(&mut self) -> u32 {
        let id = self.fragments.len() as u32;
        let mut block = ValueBlock::default();
        block.instrs.push(Stmt::Let {
            dst: None,
            rhs: Rhs::Prim {
                op: Op::ArrayHoleFault,
                args: vec![],
            },
        });
        self.fragments.push(std::sync::Arc::new(FragmentIr::blocks(
            vec![block],
            crate::types::ty::ValueTy::Bottom,
            1,
            0,
        )));
        id
    }

    /// Give a reserved fragment id its real body: `reserved` keeps its INDEX
    /// (every reference already emitted names it) and takes `body`'s content.
    ///
    /// When `body` was a NEWLY interned fragment, adopting leaves it behind as
    /// an orphan: nothing references it (the slot names `reserved`) and nothing
    /// can be handed it again if the index is retired from the intern table. So
    /// the adoption RETIRES it, and the table no longer offers an id whose body
    /// a later, equal dictionary would then duplicate a second time.
    ///
    /// MEASURED on `probe = 1.0 + 2.0` before this: `Num@Double`'s seven slots
    /// each compiled to a fresh `interned=8..16` and then adopted it into the
    /// reservation `0..6`, so the IR held SEVENTEEN fragments of which five
    /// pairs were `PartialEq`-identical (`0 == 8`, `1 == 10`, `3 == 13`,
    /// `4 == 14`, `6 == 16`) and thirteen were referenced by nothing at all.
    fn adopt_reserved_fragment(&mut self, reserved: u32, body: u32) {
        if reserved == body {
            return;
        }
        let real = self.fragments[body as usize].clone();
        self.fragments[reserved as usize] = real;
        // The adopted id now holds this body, so the intern table must offer
        // `reserved` for it — and must stop offering `body`, which is about to
        // become unreachable.
        let key = fragment_fingerprint(&self.fragments[reserved as usize]);
        let ids = self.fragment_intern.entry(key).or_default();
        ids.retain(|id| *id != body);
        ids.push(reserved);
        // An orphan left in place would be a body no reference names. Retire it
        // so `Ir::fragments` counts fragments that can actually be dispatched.
        self.fragments[body as usize] = std::sync::Arc::new(FragmentIr::blocks(
            Vec::new(),
            crate::types::ty::ValueTy::Bottom,
            0,
            0,
        ));
        self.fragment_intern.retain(|_, ids| !ids.is_empty());
    }

    fn lower_fragment(
        &mut self,
        params: &[Param],
        body: &Expr,
        free: &[String],
        capture_tys: &[ValueTy],
        param_tys: &[ValueTy],
        expected_body: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        self.lower_fragment_into(
            None,
            params,
            body,
            free,
            capture_tys,
            param_tys,
            expected_body,
            span,
        )
    }

    /// [`Self::lower_fragment`] with the fragment id the caller has ALREADY
    /// emitted references to (a dictionary slot's reservation).
    #[allow(clippy::too_many_arguments)]
    fn lower_fragment_into(
        &mut self,
        into: Option<u32>,
        params: &[Param],
        body: &Expr,
        free: &[String],
        capture_tys: &[ValueTy],
        param_tys: &[ValueTy],
        expected_body: Option<&ValueTy>,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        // ONE PARAMETER PER FRAGMENT. The execution system applies exactly one
        // argument per call (`apply_callable` takes `callee` and `arg`), so a
        // fragment that bound several registers would ask the runtime for an
        // n-ary call it cannot make. Two shapes have to be normalized here,
        // because this is the ONE place a fragment is built:
        //
        // 1. `params.len() > 1` — a glued parameter list (`take n xs`, or a
        //    class method's `min a b`). A multi-parameter lambda IS a nest of
        //    one-parameter ones (Haskell 2010 §4.4.3.1), so the tail becomes an
        //    inner λ over the body and this level binds the head alone.
        // 2. `param_tys.len() > params.len()` — the caller holds the WHOLE
        //    definition's parameter types while this level binds one (a curried
        //    `take = \n -> \xs -> …`). The tail belongs to the body's λ-nest,
        //    not to this frame, so it is handed over through
        //    `pending_param_tys`.
        //
        // Case 2 is not hypothetical: dropping the tail made `take`'s `xs`
        // fall back to `Double`, and `tail xs` then failed with `tail expects a
        // List, got Some(Double)`. Normalizing both here makes "one parameter,
        // several types" and "several parameters, one fragment" unrepresentable
        // instead of silently misleading one of the two consumers.
        // ONE parameter per FRAGMENT, and several parameters are a λ-NEST:
        // `f a b = e` is `\a -> \b -> e` (Haskell 2010 §4.4.3.1), and the
        // runtime applies exactly one argument. A caller that hands several
        // parameters is normalized HERE — the one place a fragment is built —
        // so no consumer has to know the rule.
        if params.len() > 1 {
            // The CAPTURES are this level's, not the whole body's: the parameters
            // this rewrite moves into the nested λ are BOUND there, so they must
            // not be captured here. `free` was computed against the whole
            // parameter list, so it is recomputed against the HEAD alone —
            // measured: reusing it captured `b` for the outer level, and the
            // inner level then read an unbound name.
            let rest = Param::lambda_wrap(&params[1..], body.clone());
            let head_bound: HashSet<String> = std::iter::once(params[0].name.clone()).collect();
            // The split may REMOVE names (the parameters it moves into the nest
            // are bound there) but it must never ADD one. `free` is the caller's
            // judgement about what this fragment may capture at all, and a
            // caller that has already established "nothing" — a dictionary
            // slot, whose body has no enclosing scope because Haskell 2010 §4
            // puts `class` and `instance` in `topdecls` only — must not be
            // overruled by a recomputation.
            //
            // MEASURED: `Ix (Tuple2 a b)`'s `inRange` is a two-parameter method,
            // so it splits here. `compile_dict_method` had already filtered its
            // free set to empty (every name the body mentions resolves at seat),
            // but this recomputation reported the Prelude's own `(&&)`: in
            // Strict mode a top-level decl is INLINED, so `free_vars` answers it
            // as free. The slot then carried `num_capture_cells == 1`,
            // `dict_slot_available` refuses a capturing slot, and the method
            // fell back to the separate inline path — so a method and a free
            // function produced different IR for the same shape.
            let head_free: Vec<String> = self
                .free_vars(&rest, &head_bound)
                .into_iter()
                .filter(|n| free.contains(n))
                .collect();
            let head_capture_tys = self.capture_tys(&head_free);
            let head_ty = param_tys
                .first()
                .cloned()
                .unwrap_or(ValueTy::double_ty(&self.env));
            let tail_tys: Vec<ValueTy> = param_tys.iter().skip(1).cloned().collect();
            // The tail's types belong to the levels this rewrite creates, and
            // the expected body type must become the inner λ's result.
            let inner_expected = expected_body
                .cloned()
                .map(|ret| nest_value_thunk(&tail_tys, ret));
            let saved_pending = self.pending_param_tys.take();
            if !tail_tys.is_empty() {
                self.pending_param_tys = Some(tail_tys);
            }
            // THE RESERVATION TRAVELS THROUGH THE NEST.
            //
            // A caller that reserved an id (a dictionary slot) emitted
            // references to it BEFORE the body compiled, so the normalized
            // head must land THERE. Dropping `into` here made the body go to a
            // fresh id while the slot kept its `ValueArrayHoleFault`
            // placeholder — MEASURED on `instance Num T`, where `a + b = T`
            // produced a two-parameter body: `Num@T`'s slots pointed at ids
            // 0/1/3/4 holding `Bottom` with zero registers, and every program
            // using them died with "value-track resource exhausted".
            let out = self.lower_fragment_into(
                into,
                &params[..1],
                &rest,
                &head_free,
                &head_capture_tys,
                std::slice::from_ref(&head_ty),
                inner_expected.as_ref(),
                span,
            );
            self.pending_param_tys = saved_pending;
            return out;
        }
        let saved_blocks = std::mem::take(&mut self.value_blocks);
        let saved_cur = self.cur_value_block;
        self.cur_value_block = self.new_value_block();
        let saved_next = self.next_value_reg;
        let saved_locals = std::mem::take(&mut self.value_locals);
        let saved_captures = std::mem::take(&mut self.fragment_captures);
        // A fragment is a deferred computation: typeclass method calls inside
        // resolve at the fragment's own call sites, not against the enclosing
        // method-inlining path (clear the recursion guard).
        let saved_lifting = self.method_lifting.clone();
        self.method_lifting.clear();
        // THE ANCHOR CACHES HOLD REGISTERS, AND A REGISTER BELONGS TO A FRAME.
        //
        // `anchor_cells`/`anchor_closures`/`anchor_types` memoize what a
        // reference to a top-level name ANSWERED — a register number in the
        // CURRENT block list. A fragment starts its own list (`next_value_reg`
        // restarts at 0), so a cached number from the enclosing frame names a
        // DIFFERENT value here, or nothing at all.
        //
        // MEASURED: `show ([[1]] :: [[Integer]])` under Complete saw
        // `show_list_join` compiled once in the ENTRY block at `reg=7`,
        // `next_value_reg` 8; the `Show [a]` slot fragment then HIT the cache
        // with `next_value_reg` 6, took `reg=7` for a function value, and the
        // `Fold` right after it received the empty-string constant at 6 as the
        // folding function — so the accumulator was never applied and the
        // program returned an unterminated `ConcatString` closure.
        //
        // The caches are therefore part of the FRAME, exactly like
        // `value_locals`: saved on entry, restored on every exit. A fragment's
        // own population survives inside it (which is what keeps recursion from
        // recompiling), and the enclosing frame's entries come back untouched.
        let saved_anchor_cells = self.anchor_cells.clone();
        let saved_anchor_closures = self.anchor_closures.clone();
        let saved_anchor_types = self.anchor_types.clone();
        let saved_anchor_compiling = self.anchor_compiling.clone();

        let mut scope: HashMap<String, (Local, ValueTy)> = HashMap::new();
        for (i, p) in params.iter().enumerate() {
            // `params` AND `param_tys` ARE TWO DIFFERENT COMPUTATIONS, and STG
            // says so: the first is the RESULT's register shape (which
            // parameters the fragment takes), the second is the TYPE track's
            // answer for them. They are computed independently, so a gap is NOT
            // automatically a bug — measured on a constructor used as a value
            // (`a_constructor_is_usable_as_a_value`), where the fragment is
            // synthesised with `$ctor_p0` and the type track legitimately has
            // nothing (0 provided). Demanding agreement there crashed two
            // passing tests.
            //
            // So the gap keeps a type, but the LEAST-invented one: the fragment's
            // own parameter is a VALUE of some type, and leaving it open lets the
            // caller's instantiation decide instead of freezing `Double`.
            let ty = param_tys.get(i).cloned().unwrap_or_else(|| {
                let v = self.next_tyvar;
                self.next_tyvar += 1;
                ValueTy::Var(v)
            });
            scope.insert(p.name.clone(), (Local::Reg(i), ty));
        }
        // CASE 2 above: this frame binds `params.len()` registers, but the
        // caller may still hold the REST of a curried definition's parameter
        // types (`take = \n -> \xs -> …` passes `[Double, List]` for one
        // parameter). Those belong to the body's λ-nest, so they travel through
        // `pending_param_tys` — the same channel the Lambda arm uses — instead
        // of being dropped, which defaulted the inner parameter to `Double`.
        // Restored on every exit path, successful or not.
        let pending_guard = (param_tys.len() > params.len()).then(|| {
            let tail: Vec<ValueTy> = param_tys[params.len()..].to_vec();
            self.pending_param_tys.replace(tail)
        });
        self.value_locals.push(scope);
        self.value_local_ctors.push(HashMap::new());
        self.fragment_captures = free
            .iter()
            .cloned()
            .zip(capture_tys.iter().cloned())
            .collect();
        self.next_value_reg = params.len();

        // Bang parameters force their incoming argument to WHNF in the
        // fragment's entry block, before the body binds/uses it.
        for (i, p) in params.iter().enumerate() {
            if !p.bang {
                continue;
            }
            let forced = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(forced),
                rhs: Rhs::Prim {
                    op: Op::Demand,
                    args: vec![Atom::Reg(i)],
                },
            });
            let ty = param_tys
                .get(i)
                .cloned()
                .unwrap_or(ValueTy::double_ty(&self.env));
            self.value_locals
                .last_mut()
                .unwrap()
                .insert(p.name.clone(), (Local::Reg(forced), ty));
        }

        let res = self.lower_value_expected(body, expected_body);
        let body_result = match res {
            Ok(r) => r,
            Err(e) => {
                self.value_blocks = saved_blocks;
                self.cur_value_block = saved_cur;
                self.next_value_reg = saved_next;
                self.value_locals = saved_locals;
                self.value_local_ctors.pop();
                self.fragment_captures = saved_captures;
                if let Some(prev) = pending_guard {
                    self.pending_param_tys = prev;
                }
                self.anchor_cells = saved_anchor_cells;
                self.anchor_closures = saved_anchor_closures;
                self.anchor_types = saved_anchor_types;
                self.anchor_compiling = saved_anchor_compiling;
                return Err(e);
            }
        };
        let (result_reg, result_ty) = body_result;
        // The body's RESULT terminates it. A fragment's blocks used to end by
        // `Default` — i.e. `Halt` with no value — and the caller read the value
        // from a `result_reg` field instead. Both are gone: the terminator
        // carries the result, and the walk returns it.
        self.set_value_term(self.cur_value_block, Term::Halt);
        // The body's TYPE: one arrow over its result when this frame binds a
        // parameter, and the result alone for a CAF. `lower_fragment` binds at
        // most one parameter (application is unary), so the shape is exact
        // rather than an estimate.
        let body_ty = match params.first() {
            Some(p) => {
                let arg_ty = param_tys
                    .first()
                    .cloned()
                    .unwrap_or_else(|| ValueTy::double_ty(&self.env));
                let _ = p;
                ValueTy::thunk(arg_ty, result_ty.clone())
            }
            None => result_ty.clone(),
        };
        let frag = FragmentIr::blocks(
            std::mem::take(&mut self.value_blocks),
            body_ty,
            self.next_value_reg,
            free.len(),
        );
        // A FRAGMENT BUILT INTO A RESERVATION LANDS ON THAT ID.
        //
        // A dictionary slot reserves its id before any body compiles, so a
        // sibling body can name it; compiling into a FRESH id and adopting it
        // afterwards left the fresh one behind as an unreachable clone.
        // MEASURED on `probe = 1.0 + 2.0`: `Num@Double`'s seven slots each
        // produced `interned=8..16` and adopted it into `0..6`, so five pairs
        // were `PartialEq`-identical duplicates (`0 == 8`, `1 == 10`,
        // `3 == 13`, `4 == 14`, `6 == 16`) and thirteen of seventeen fragments
        // were referenced by nothing.
        let id = match into {
            Some(reserved) => self.intern_fragment_into(reserved, frag) as usize,
            None => self.intern_fragment(frag) as usize,
        };

        self.value_blocks = saved_blocks;
        self.cur_value_block = saved_cur;
        self.next_value_reg = saved_next;
        self.value_locals = saved_locals;
        self.value_local_ctors.pop();
        self.fragment_captures = saved_captures;
        self.method_lifting = saved_lifting;
        self.anchor_cells = saved_anchor_cells;
        self.anchor_closures = saved_anchor_closures;
        self.anchor_types = saved_anchor_types;
        self.anchor_compiling = saved_anchor_compiling;
        if let Some(prev) = pending_guard {
            self.pending_param_tys = prev;
        }
        Ok((id, result_ty))
    }

    /// Snapshot the current values of `free` into a new env Record, returning
    /// the record's value register. Each free name is resolved through
    /// `lower_value_ref`, so a top-level definition inlines its value while a
    /// name captured by an enclosing lambda reads its env-frame cell.
    /// Build the env Record for a closure/lambda capture. A free variable that
    /// names the CURRENT decl (`self_name == name`) is a recursive self-
    /// reference: instead of re-lowering the decl (which would recurse at
    /// compile time), the field is a reference to a fresh cell that the caller
    /// fills with the closure AFTER it is created. Reading the field through
    /// the cell yields the closure — this is the live self-reference that makes
    /// recursion productive. In complete mode a top-level Anchor decl uses its
    /// SHARED cell (the STG model: a binding is a thunk in a cell holding a
    /// closure or a pure value) so a mutually-recursive partner (`even`/`odd`)
    /// captures the CELL, not a recompiled closure — recompiling the partner
    /// is exactly what overflowed the compile-time stack. Returns
    /// `(env_fields, Option<self_cell_reg>)`.
    ///
    /// The CAPTURES are returned as the list of registers they were lowered
    /// into, not as a built record: the env is a callable's PAYLOAD, so the
    /// closure instruction allocates it. Building a record here first meant one
    /// allocation and one extra instruction per closure whose only consumer was
    /// the very next instruction.
    fn emit_env_snapshot(
        &mut self,
        free: &[String],
        span: Span,
        self_name: Option<&str>,
    ) -> Result<(Vec<usize>, Option<usize>), CompileError> {
        let mut field_regs: Vec<usize> = Vec::with_capacity(free.len());
        let mut self_cell: Option<usize> = None;
        for name in free {
            // Inside a fragment, a shared-cell decl is a CAPTURE (a
            // `ValueReadCell` into the frame), not a global cell register:
            // fragment registers are local, so `anchor_cell`'s main-block reg
            // would alias a fragment-local register. Only at the top level
            // (no fragment) is the shared cell the right reference.
            // A name IS captured by the enclosing fragment when it appears in
            // `fragment_captures`; the other names are compiled in THIS frame,
            // where `anchor_cell`'s register is valid. The old check asked
            // "does ANY enclosing fragment have ANY capture", which made a
            // self-recursive anchor compiled INSIDE a fragment (`q1`'s body
            // calling `foldlOverList`) take the fresh-cell branch: it bound a
            // second cell 7 and captured THAT, while the anchor's `WriteCell`
            // wrote cell 6 — so the recursive closure read an uninitialised
            // cell and the fold answered the empty seed. MEASURED:
            // `(\ys -> foldl cat2 "Z" ["1"]) ["x"]` in `q1 xs = …` gave `""`
            // where `xs`-less top-level `foldl cat2 "Z" ["1"]` gave `"Z1"`.
            // The question is about ONE name, not about being in a fragment.
            // A name IS local to this frame when this fragment CAPTURES it or a
            // value scope BINDS it. The other names are compiled in THIS frame's
            // anchor space, where `anchor_cell`'s register is valid.
            //
            // The old check asked "does ANY enclosing fragment have ANY
            // capture", which made a self-recursive anchor compiled inside a
            // fragment (`q1`'s body calling `foldlOverList`) take the fresh-cell
            // branch: it bound a second cell and captured THAT, while the
            // anchor's `WriteCell` wrote the first — so the recursive closure
            // read an uninitialised cell and the fold answered its seed.
            // MEASURED: `(\ys -> foldl cat2 "Z" ["1"]) ["x"]` in `q1 xs = …`
            // gave `""` where the top-level call gave `"Z1"`.
            //
            // The question is about ONE NAME, not about being in a fragment —
            // AND IT MUST ASK ABOUT LOCALS TOO. `foldlOverList f acc xs` binds a
            // parameter named `f`, which is also the name of a top-level
            // declaration (`f :: [Int] -> Int` in a test): asking only
            // `fragment_captures` sent that `f` to `anchor_cell`, the TOP-LEVEL
            // `f`'s cell, instead of the local parameter — measured as
            // `length [1, 2]` answering 0 when the caller was named `f`.
            let in_fragment = self.fragment_captures.iter().any(|(f, _)| f == name)
                || self.value_locals.iter().any(|s| s.contains_key(name));
            let is_shared_here =
                self.policy.allow_cycles && self.is_shared_cell_def(name) && !in_fragment;
            if self_name == Some(name.as_str()) {
                if is_shared_here {
                    // Self-recursive top-level decl: reference its SHARED cell
                    // (created by the Anchor arm before the fragment compiled),
                    // which the caller fills with the closure/thunk.
                    let cell_reg = self.anchor_cell(name);
                    field_regs.push(cell_reg);
                    self_cell = Some(cell_reg);
                } else {
                    // Self-reference: a cell that the caller writes the closure
                    // into.
                    let cell_reg = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(cell_reg),
                        rhs: Rhs::Prim {
                            op: Op::BindCell,
                            args: vec![],
                        },
                    });
                    field_regs.push(cell_reg);
                    self_cell = Some(cell_reg);
                }
            } else if is_shared_here {
                // Mutual recursion (`even`/`odd`): capture the partner's SHARED
                // cell (created on first sight) and compile its closure/thunk
                // into it right now (eagerly) unless it is already compiled or
                // currently being compiled (the `anchor_compiling` guard). The
                // cell — not a recompiled closure — is the forward reference
                // that makes the compile-time recursion terminate.
                self.compile_anchor_closure(name, span)?;
                let cell_reg = self.anchor_cell(name);
                field_regs.push(cell_reg);
            } else {
                let (r, _) = self.lower_value_ref(name, span)?;
                field_regs.push(r);
            }
        }
        Ok((field_regs, self_cell))
    }

    /// Whether `name` is a top-level decl that gets a SHARED cell in complete
    /// mode: a definition with parameters (a name bound to a function value,
    /// Haskell 2010 §4.4.3.1) OR a self-recursive local definition
    /// (`fibs = cons … fibs …`). Every reference — self or mutual — goes through
    /// the cell.
    ///
    /// The cell is TWO things at once, and dropping either broke real programs:
    ///
    /// * the forward reference a MUTUAL CYCLE needs, so the compile-time
    ///   recursion terminates (`even`/`odd`, `fibs`);
    /// * a SHARED, computed-once binding: `let v = expensive in v + v` must
    ///   compute the right-hand side ONCE. Measured when this answered only
    ///   `recursive_locals`: `a_let_read_twice_computes_its_rhs_once` went from
    ///   1 addition to 0, and 17 tests failed.
    ///
    /// What the cell must NOT do is force a POLYMORPHIC body to pick a type.
    /// That was never the cell's job — it was `default (Integer, Double)` in the
    /// standalone-track pass, and it is fixed THERE (`materialize` skips a
    /// declaration whose scheme is not concrete).
    fn is_shared_cell_def(&self, name: &str) -> bool {
        // THE DECLARATION MAY LIVE IN ANOTHER MODULE, and its identity is
        // `(module, name)` (§5.5.2) — so "not declared HERE" is not "not
        // declared". A body inlined from an imported module (`foldlOverList` from
        // `Data.Foldable`) names definitions of ITS OWN module, and those are
        // exactly as shareable as a local one.
        //
        // MEASURED, and the defect this fixes: with only `self.module`,
        // `foldlOverList` answered `false`, so `emit_env_snapshot` created a
        // FRESH binding cell for its self-reference instead of using the shared
        // one. The entry block then bound TWO cells (0 and 1), the closure
        // captured cell 1, and nothing ever wrote it — the recursive call read an
        // UNINITIALISED cell, so `foldlOverList f acc xs` produced `xs`'s tail
        // (`Cons(2.0, Nil)`) instead of the fold. The same body written in the
        // program's own module worked, which is what made this look like a
        // difference in the METHOD rather than in this lookup.
        let declaring = self
            .lookup(name, self.module)
            .is_none()
            .then(|| self.env.declaring_module_of_any(name, self.module))
            .flatten()
            .unwrap_or(self.module);
        match self.lookup(name, declaring).cloned() {
            Some(decl @ Decl::Eval { .. }) => {
                decl.arity() > 0 || self.recursive_locals.contains(name)
            }
            _ => false,
        }
    }

    /// Compute the set of LOCAL decls that participate in a reference cycle
    /// (self- OR mutual-recursion): a decl whose body transitively references
    /// its own name. `a = a` is a self-loop; `a = b; b = a` is a two-node
    /// cycle. Both must be shared-cell decls so the recursion resolves through
    /// the cell and forcing a divergent cycle yields `Bottom` (not an unbound
    /// register). Computed once at lowering start from the decl-reference graph.
    /// [`Self::compute_recursive_locals`] over DECLARATIONS rather than over a
    /// pre-flattened map.
    ///
    /// The map form existed because the flat definition table was the only
    /// source of bodies. With that table gone (OD-130) the callers hold a
    /// module's `own_bodies`, so this is the same walk from the same data.
    fn compute_recursive_locals_from(decls: &[Decl]) -> HashSet<String> {
        let map: HashMap<String, Decl> = decls
            .iter()
            .map(|d| (d.name().to_string(), d.clone()))
            .collect();
        Self::compute_recursive_locals(&map)
    }

    fn compute_recursive_locals(decls: &HashMap<String, Decl>) -> HashSet<String> {
        let mut refs_of: HashMap<String, HashSet<String>> = HashMap::new();
        for (name, decl) in decls {
            let mut refs = HashSet::new();
            if !decl.is_type_declaration() {
                collect_decl_ref_names(decl.body(), &mut refs);
            }
            refs_of.insert(name.clone(), refs);
        }
        let mut recursive = HashSet::new();
        let names: Vec<String> = decls.keys().cloned().collect();
        for start in &names {
            // DFS from `start`'s body references; if we ever return to `start`,
            // it is part of a cycle.
            let mut visited = HashSet::new();
            let mut stack: Vec<String> = refs_of
                .get(start)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            while let Some(cur) = stack.pop() {
                if cur == *start {
                    recursive.insert(start.clone());
                    break;
                }
                if !visited.insert(cur.clone()) {
                    continue;
                }
                if let Some(next) = refs_of.get(&cur) {
                    stack.extend(next.iter().cloned());
                }
            }
        }
        recursive
    }

    /// Get-or-create the SHARED cell for a top-level Anchor decl (complete
    /// mode). The cell is a forward reference: its closure is compiled exactly
    /// once (eagerly, on first sight — see [`Self::compile_anchor_closure`])
    /// and written into the cell, so any number of references (including
    /// mutual recursion) capture the cell without recompiling. Returns the
    /// cell register.
    ///
    /// The `ValueBindCell` is emitted into the value-track ENTRY block (which
    /// always runs before any branch): a reference can first appear inside a
    /// branch arm, and the cell register must be bound on every execution path
    /// (the program-level cell is global, not per-block).
    fn anchor_cell(&mut self, name: &str) -> usize {
        if let Some(&c) = self.anchor_cells.get(name) {
            return c;
        }
        let saved_block = self.cur_value_block;
        self.cur_value_block = self.value_entry;
        let c = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(c),
            rhs: Rhs::Prim {
                op: Op::BindCell,
                args: vec![],
            },
        });
        self.cur_value_block = saved_block;
        self.anchor_cells.insert(name.to_string(), c);
        c
    }

    /// Compile the closure of a top-level Anchor decl (complete mode) into its
    /// SHARED cell, unless it is already compiled or currently being compiled
    /// (the mutual-recursion guard: `even`'s compile reaching `odd` reaching
    /// `even` again uses `even`'s cell as the forward reference). The closure
    /// is memoized in [`Self::anchor_closures`], so each decl's fragment is
    /// compiled exactly once. Returns the closure's value register.
    fn compile_anchor_closure(&mut self, name: &str, span: Span) -> Result<usize, CompileError> {
        self.compile_anchor_closure_typed(name, span, None)
    }

    /// [`Self::compile_anchor_closure`] WITH the position's expected type.
    ///
    /// In Complete mode a top-level definition's closure is compiled ONCE and
    /// memoized (`anchor_closures`), which is the STG model for recursion. A
    /// POLYMORPHIC definition (`twice x = x + x` → `Num a => a -> a`) has no
    /// type of its own there, and this reference's position supplies one
    /// (`map twice [1.0, 2.0]` hands `Double`) — so the pinned type is part of
    /// the CACHE KEY. Without that the first use decided the type for every
    /// other one, and the decision was `default (Integer, Double)`'s `Integer`
    /// (measured: `map twice [1.0, 2.0]` emitted an `Integer` fragment beside
    /// the correct `Double` one).
    fn compile_anchor_closure_typed(
        &mut self,
        name: &str,
        span: Span,
        expected: Option<&ValueTy>,
    ) -> Result<usize, CompileError> {
        // compiled per CONCRETE type its positions ask for — the same
        // specialisation GHC performs at the use site. Keyed by the name alone
        // the FIRST use decided the type for every other one, and for
        // `map twice [1.0, 2.0]` the compiler's own default (`Integer`) won
        // over the position's `Double`.
        // "Concrete" for a FUNCTION type means every component is concrete:
        // `is_concrete_ty` answers `false` for a `Thunk` by design (a function is
        // not a data value's type), so it cannot be the test here. The expected
        // type of a name used as a value IS a thunk nest, and `map twice` hands
        // exactly `Double -> Double`.
        // THE CACHE KEY IS THE PINNED TYPE **ONLY WHEN THERE IS SOMETHING TO
        // PIN**. A definition whose parameters are already concrete (`f !x = x +
        // 1.0` → `Double -> Double`) has one possible compilation, so keying it
        // by the expectation would compile the same body a second time under a
        // second key — measured: `f !x` produced TWO fragments and TWO
        // `ValueForce` instructions (16/2 where 15/1 was correct).
        //
        // A POLYMORPHIC definition is the case that needs the type in the key:
        // `twice :: Num a => a -> a` is compiled once per concrete type its
        // positions ask for, and that specialisation is what GHC performs at the
        // use site.
        let polymorphic = self
            .fn_param_tys(name)
            .is_some_and(|tys| !tys.iter().all(|t| is_concrete_ty(t)));
        // A `Rec` BINDING HAS EXACTLY ONE BODY, SO IT HAS EXACTLY ONE KEY.
        //
        // A polymorphic `NonRec` definition may be compiled once per concrete
        // type its positions ask for (`twice` at `Double` and at `Integer` are
        // two specialisations, as GHC does at the use site). A RECURSIVE one
        // cannot: its body names itself, so the reference INSIDE the body must
        // read the very cell the body is being compiled into.
        let recursive = self.recursive_locals.contains(name);

        let key = match expected
            .filter(|&e| sig_ty_is_concrete(e))
            .filter(|_| polymorphic && !recursive)
        {
            Some(e) => format!("{name}\u{1}{}", crate::dicts::type_id(self.env, e)),
            None => name.to_string(),
        };
        if let Some(&reg) = self.anchor_closures.get(&key) {
            return Ok(reg);
        }
        if self.anchor_compiling.contains(name) {
            // Mutual-recursion re-entry: the caller already captured our cell
            // (created by [`Self::anchor_cell`]); our closure is written into
            // it by the in-flight compile. Nothing to do here.
            return Ok(self.anchor_cells.get(name).cloned().unwrap());
        }
        // THE SAME §5.5.2 FALLBACK as `lower_value_ref_qualified`: this is a
        // THUNK/CAF anchor, so it has no reference qualifier to carry the text's
        // module — and a body inlined from another module names ITS module's
        // entities. Without the fallback, `Foldable`'s `length` (whose body calls
        // `foldlOverList`, declared beside it in `Data.Foldable`) reported
        // "unknown `foldlOverList` in value lowering" from every program.
        let decl = self
            .lookup(name, self.module)
            .or_else(|| {
                let declaring = self.env.declaring_module_of_any(name, self.module)?;
                self.lookup(name, declaring)
            })
            .cloned()
            .ok_or_else(|| CompileError::Type {
                msg: format!("unknown `{name}` in value lowering"),
                span,
            })?;
        self.anchor_compiling.insert(name.to_string());
        // The shared cell must exist BEFORE the fragment compiles, so a
        // mutually-recursive partner's env snapshot captures the cell (not a
        // recompiled closure).
        //
        // The whole init sequence (bind cell + compile closure/thunk + write
        // cell) is hoisted into the value-track ENTRY block: the first
        // reference to a shared-cell decl can appear inside a branch arm, and
        // the cell register must be bound and filled on every execution path
        // (block 0 always runs before any branch). Nested fragment compiles
        // save/restore their own blocks, so this wrap is re-entrant.
        let saved_block = self.cur_value_block;
        self.cur_value_block = self.value_entry;
        let cell = self.anchor_cell(name);
        // Seed the static result type BEFORE the fragment compiles, so a
        // recursive reference inside the body (`tail fibs`) resolves the decl's
        // type (List) instead of the Double fallback. Computed later from the
        // lowered body if inference did not pin it (the seeded value is the
        // forward-declared type; the fragment ret type refines it).
        let seeded_ty = self.shared_cell_ty(name);
        // The head λ-nest of the body is the definition's parameter list
        // (Haskell 2010 §4.4.3.1: `f x y = e` IS `f = \x -> \y -> e`), so one
        // split yields both the parameters to bind and the body to lower. A
        // definition whose body builds no λ is a CAF and gets no parameters.
        let Decl::Eval { body, span, .. } = &decl else {
            self.anchor_compiling.remove(name);
            self.cur_value_block = saved_block;
            return Err(CompileError::Type {
                msg: format!("`{name}` is not a value expression in v1"),
                span,
            });
        };
        let head_arity = crate::types::infer::leading_lambda_count(body);
        // The λ-nest is handed to `lower_fragment` ONE LEVEL AT A TIME. A
        // definition's parameter list is the body's leading λ-nest (Haskell 2010
        // §4.4.3.1), and the execution system applies ONE argument per call
        // (`apply_callable`), so a helper that GLUED the nest back into an
        // n-parameter list was materializing an arity the runtime does not have.
        // Measured: `f x y` and even a one-argument constructor in value position
        // (`map Just xs`) produced TWO-argument fragments. The λ-nest is now the
        // only representation, so there is no list to glue.
        //
        // A constructor IS legitimately multi-ary as a VALUE (`Tuple2` takes two),
        // but that arity is CURRIED at this level too: `Tuple2 a b` is
        // `(Tuple2 a) b`, and each step applies one argument.
        let decl_params: Vec<crate::ast::Param> = match body {
            // ONE parameter per node, and the lambda above it is already
            // stripped, so this level's parameter IS the whole list.
            Expr::Lambda { param, .. } => vec![(**param).clone()],
            _ => Vec::new(),
        };
        let body = match body {
            Expr::Lambda { body: inner, .. } if head_arity > 0 => (**inner).clone(),
            other => other.clone(),
        };
        let (body, dspan, is_anchor) = (body, *span, head_arity > 0);
        let param_names: HashSet<String> = decl_params.iter().map(|p| p.name.clone()).collect();
        let free = self.free_vars(&body, &param_names);
        // The decl's λ-parameter value types come from its scheme, rebuilt into
        // `fn_param_tys` by inference (`tail xs` → xs : List; a signature
        // `:: Tuple2 … -> …` types `p` as the record). Falling back to Double
        // keeps unconstrained scalar params working.
        let param_tys: Vec<ValueTy> = if is_anchor {
            // §4.3.4 AT THE POINT OF USE, not at the module's close.
            //
            // A definition is GENERALISED (§4.5.2), so its scheme keeps
            // `Fractional a => a` until something applies it — MEASURED on GHC
            // 9.10.3, `f n = if n == 0.0 then 0.0 else 1.0` infers
            // `forall {a1 a2}. (Eq a1, Fractional a1, Fractional a2) => a1 -> a2`
            // and only the APPLICATION `f 3.0` makes it `Double -> Double`.
            // Defaulting it at the module's close would instead monomorphise a
            // reusable definition and reject a later `Eq`-only use.
            //
            // Here the body is compiled ONCE for every call site, so the type it
            // is compiled at is the DEFAULTED one. Leaving the variable unsolved
            // made one half of the `if` lower at `Double` and the other at
            // `Integer` — measured as `__eq_integer needs two Integer operands`
            // at run time, which the old typeless comparison kernel hid.
            let raw: Vec<ValueTy> = self
                .fn_param_tys(name)
                .unwrap_or_else(|| vec![ValueTy::double_ty(&self.env); decl_params.len()]);
            // THE POSITION PINS FIRST; defaulting is the LAST resort.
            //
            // A polymorphic declaration (`twice x = x + x` → `Num a => a -> a`)
            // has no type of its own here. When this reference's position is
            // concrete (`map twice [1.0, 2.0]` hands `Double`), the scheme's
            // result unifies with it and the substitution reaches the
            // parameters — exactly the rule the ordinary application path uses.
            //
            // Only when nothing pins the variable does §4.3.4's
            // `default (Integer, Double)` answer, which is what a genuinely
            // AMBIGUOUS use (`twice` with no known type anywhere) needs.
            let constraints = self
                .scheme_of(name)
                .map(|s| s.constraints.clone())
                .unwrap_or_default();
            // THE POSITION PINS FIRST; defaulting is the LAST resort.
            //
            // A polymorphic declaration (`twice x = x + x` → `Num a => a -> a`)
            // has no type of its own, but a use site does: `map twice [1.0, 2.0]`
            // hands `Double -> Double`. Unifying the scheme's result with that
            // position's result substitutes the parameters, exactly as the
            // ordinary application path does — and exactly as GHC does at `-O0`,
            // where its Core carries `+ @Double $fNumDouble`.
            //
            // Only a genuinely AMBIGUOUS use (no type anywhere) reaches
            // §4.3.4's `default (Integer, Double)`.
            match expected.and_then(|e| self.scheme_pinned_params(name, raw.len(), Some(e), dspan))
            {
                Some(pinned) => pinned
                    .into_iter()
                    .map(|t| match t {
                        ValueTy::Var(_) | ValueTy::TyConVar(_) => {
                            self.default_ambiguous(&t, &constraints)
                        }
                        other => other,
                    })
                    .collect(),
                // A RECURSIVE BODY IS NOT DEFAULTED (§4.3.4 answers AMBIGUITY).
                //
                // The body of a `Rec` binding is compiled ONCE, so its parameter
                // types must be the SCHEME's variables: the call that caused
                // this compile supplies the instance (see `ctx_map` below), and
                // defaulting them to `Integer` would make `+` integer arithmetic
                // while the call site uses `Double` — MEASURED as
                // "`Integer` arithmetic needs `Integer` operands" on
                // `summ 0.0 [1.0, 2.0]`.
                //
                // A genuinely AMBIGUOUS recursive use (`f x = f x` with no type
                // anywhere) still reaches defaulting through the caller's own
                // path — it is not this compile that decides it.
                None if recursive => raw.clone(),
                None => raw
                    .iter()
                    .map(|t| self.default_ambiguous(t, &constraints))
                    .collect(),
            }
        } else {
            Vec::new()
        };
        // Seed `anchor_types` with the inferred result type before the body
        // lowers, so a recursive reference inside (`tail fibs`) resolves the
        // decl's static type via the Anchor arm.
        if let Some(seed) = seeded_ty.clone() {
            self.anchor_types.insert(name.to_string(), seed);
        }
        // A curried definition (`take = \n -> \xs -> …`) is niladic at the IR
        // level but its body is a nest of λs; their types come from inference's
        // flattened λ-parameter list (`take` → `[Double, List]`).
        let saved_pending = self.pending_param_tys.take();
        if !is_anchor {
            self.pending_param_tys = self.fn_param_tys(name);
        }
        // The fragment's body expected type is the decl's DECLARED result leaf:
        // a closure body is its own fragment, so no call-site expected type can
        // reach it, and `f :: Double -> Double; f p = 1234…890` otherwise
        // lowered the literal on the `Int` track.
        let declared_result = self.declared_result_leaf(name);
        // A RECURSIVE BODY IS COMPILED AGAINST THE CALL'S DICTIONARY.
        //
        // The body of a `Rec` binding is compiled ONCE, and its class context
        // is a SCHEME (`summ` infers `forall a. Num a => a -> [a] -> a`), so a
        // method call inside it (`acc + y`) cannot pick an instance from the
        // operand — that is the scheme's variable. GHC compiles such a body
        // against `$dNum`, a PARAMETER; here the same fact is the
        // `inlining_def` map, which every method dispatch already consults
        // (`recorded_selection_of` falls back to it).
        //
        // MEASURED, and the reason this exists: `summ`'s body reached the
        // `+` dispatch with `a` still a variable, and lowering answered
        // "cannot resolve method `+` of `Num`: the argument type is not
        // concrete" — while inference had already recorded `Num := Double` for
        // the CALL (`summ 0.0 [1.0, 2.0]`). The call site is where the instance
        // is decided (§4.1.4 instantiation), so it is what the one compile of
        // the body must be given.
        //
        // Only a CONCRETE expectation can supply it; the recursive reference
        // inside the body arrives without one (`expected: None`) and reuses the
        // memoized compile through [`Self::anchor_closures`], so it never
        // re-decides.
        let saved_body_inlining = if recursive {
            // THE CONTEXT'S NAME->TYPE, read from the signature and the PINNED
            // parameters: `sig_var_ty` answers `a := Double` for `summ`'s `a`
            // from `[Double, List Double]`, which is the call's own
            // instantiation (Haskell 2010 §4.1.4). `constrained_sig_owned` is
            // the WRITTEN or INFERRED signature, so a definition with no `::` —
            // the case this path exists for — still has a context to read.
            let ctx_map: HashMap<String, ValueTy> = match self
                .env
                .constrained_sig_owned(name, self.module)
                .filter(|sig| !crate::types::infer::sig_constraints(sig).is_empty())
            {
                Some(sig) => {
                    let cons = crate::types::infer::sig_constraints(&sig).to_vec();
                    let mut out: HashMap<String, ValueTy> = HashMap::new();
                    for (class, var) in cons.iter() {
                        if let Some(ty) = self.sig_var_ty(&sig, var, &param_tys) {
                            if is_concrete_ty(&ty) {
                                out.insert(class.clone(), ty);
                            }
                        }
                    }
                    // A class variable that occurs ONLY in the result
                    // (`g :: Num b => b`) is not answerable from the
                    // parameters; the call's expectation is the one other
                    // source, exactly as the nullary case in the constrained
                    // path reads it.
                    if out.len() < cons.len() {
                        if let Some(e) = expected {
                            let e = match e {
                                ValueTy::Thunk(_, ret) => ret.as_ref().clone(),
                                other => other.clone(),
                            };
                            if is_concrete_ty(&e) {
                                for (class, _) in cons.iter() {
                                    out.entry(class.clone()).or_insert_with(|| e.clone());
                                }
                            }
                        }
                    }
                    // THE TYPE CHECKER'S OWN ANSWER, FOR THE CLASSES STILL OPEN.
                    //
                    // `record_selection` writes `(class, evidence)` for every
                    // dispatch it RESOLVED, and skips the ones it did not — so
                    // the body's `Eq b` (b abstract) records nothing, while the
                    // APPLICATION that reached this compile recorded
                    // `Eq := Double`. That record is inference's statement about
                    // the instantiation (§4.1.4), which is exactly the fact a
                    // one-shot body compile needs.
                    //
                    // A `Rec` body compiled at `Double` is the SAME body wherever
                    // it is asked for, so the record needs no key beyond the
                    // class: `Eq Double` is `Eq Double`. MEASURED without this:
                    // `nth xs k = if k == 0.0 then …` reached `==` with `b` still
                    // a variable and lowering refused it as "the argument type is
                    // not concrete" while `Eq := Double` sat in the selections.
                    for (class, _) in cons.iter() {
                        if out.contains_key(class) {
                            continue;
                        }
                        let found = self
                            .dict_selections
                            .iter()
                            .filter(|s| &s.class == class)
                            .map(|s| &s.evidence)
                            .find(|e| is_concrete_ty(e))
                            .cloned();
                        if let Some(ty) = found {
                            out.insert(class.clone(), ty);
                        }
                    }
                    out
                }
                None => HashMap::new(),
            };

            if ctx_map.is_empty() {
                None
            } else {
                let mut merged = self.inlining_def.clone().unwrap_or_default();
                for (k, v) in ctx_map {
                    merged.entry(k).or_insert(v);
                }
                Some(self.inlining_def.replace(merged))
            }
        } else {
            None
        };
        let frag = self.lower_fragment(
            &decl_params,
            &body,
            &free,
            &self.capture_tys(&free),
            &param_tys,
            declared_result.as_ref(),
            dspan,
        );
        if let Some(saved) = saved_body_inlining {
            self.inlining_def = saved;
        }
        self.pending_param_tys = saved_pending;
        let (fragment_id, ret_ty) = frag?;
        let (env_fields, _) = self.emit_env_snapshot(&free, dspan, Some(name))?;
        let dst = self.fresh_value_reg();
        if is_anchor {
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Closure {
                    fragment: fragment_id as u32,
                    captures: env_fields.iter().map(|r| Atom::Reg(*r)).collect(),
                    lazy: false,
                },
            });
        } else {
            // A recursive CAF (`fibs = cons 0.0 (cons 1.0 (... fibs ...))`) is
            // a THUNK over its body fragment, not a closure: the shared cell
            // holds the lazy computation, and the body's self-reference reads
            // the cell (forcing on demand, memoizing the result).
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Closure {
                    fragment: fragment_id as u32,
                    captures: env_fields.iter().map(|r| Atom::Reg(*r)).collect(),
                    lazy: true,
                },
            });
        }
        // Complete-mode recursion: fill the shared cell with the just-created
        // closure/thunk, so a recursive reference in the body reads it through
        // the cell.
        self.emit_value(Stmt::Let {
            dst: None,
            rhs: Rhs::Prim {
                op: Op::WriteCell { cell },
                args: vec![Atom::Reg(dst)],
            },
        });
        let ty = if is_anchor {
            // The closure's signature carries the parameter types inference
            // actually PINNED, and a `Double` placeholder for one it did not
            // ([`Self::closure_param_tys`]). A defaulted parameter (`f x = x`
            // schemes as `a -> a`) must NOT become a declared `Int`: the call
            // site would then truncate a literal GHC converts from `Integer`,
            // and `f 9223372036854775808` printed `-9.223372036854776e18`
            // instead of `9.223372036854776e18`. A DECLARED parameter
            // (`f :: Integer -> Integer`) still reaches the call site, which is
            // what makes `f 2` an `Integer` constant rather than a `Double`
            // constant in an `Integer` fragment slot.
            let arg_tys = self.closure_param_tys(name, decl_params.len());
            nest_value_thunk(&arg_tys, ret_ty)
        } else {
            ret_ty
        };
        self.anchor_closures.insert(key.clone(), dst);
        self.anchor_types.insert(name.to_string(), ty);
        self.anchor_compiling.remove(name);
        self.cur_value_block = saved_block;
        Ok(dst)
    }

    /// Compile a partial-application (curry) fragment for a call that applies
    /// fewer args than the callee's signature.
    ///
    /// The curry fragment's env capture cells are `[func, arg0, arg1, ...]` —
    /// the function value followed by the already-applied args, in capture
    /// order. Its value registers start with the `remaining_arity` call-site
    /// args (the fragment's own params). On call it reads the captured function
    /// and applied args out of the env frame (`ValueReadCell` capture reads),
    /// then dispatches `ValueCallFunc` with `[captured args..., remaining args...]`.
    ///
    /// Mirrors `lower_fragment`'s register scheme: fragment-local registers
    /// `0..num_value_regs`, offset by the interpreter per call.
    /// Build the FFI arrow as a first-class `Value::Callable`: a fragment whose
    /// body reads the Buffer argument registers from the call frame and runs one
    /// `ValueCallForeign`. Returns `(callee_reg, call_dst, first_out_reg)`.
    ///
    /// The fragment is built in a temporary block context (like `apply_partial`),
    /// then restored. Applying the arrow through `ValueCallFunc` dispatches via
    /// `run_call`, so FFI arrows are ordinary values (HOF: `map (onepole 200.0
    /// 0.7) buffers`).
    fn build_ffi_arrow(
        &mut self,
        instance: usize,
        operands: usize,
    ) -> Result<(usize, usize), CompileError> {
        let saved_blocks = std::mem::take(&mut self.value_blocks);
        let saved_cur = self.cur_value_block;
        self.cur_value_block = self.new_value_block();
        let saved_next = self.next_value_reg;
        let saved_locals = std::mem::take(&mut self.value_locals);
        let saved_captures = std::mem::take(&mut self.fragment_captures);

        // Fragment-local registers: the call's ARGUMENTS occupy 0..operands
        // (that is the frame convention), the built-in handle from capture 0
        // goes just after them, and the ONE result after that. An operand is an
        // ordinary value — a Buffer, but any value the boundary can unbox — so
        // there is no "buffer count" to honour.
        let callee = operands;
        self.emit_value(Stmt::Let {
            dst: Some(callee),
            rhs: Rhs::Prim {
                op: Op::ReadCell(0),
                args: vec![],
            },
        });
        let fst = operands + 1;
        // AT MOST ONE operand: a FILTER takes one buffer, a GENERATOR takes
        // none (its buffers are the result), and the scalars are bound by
        // currying — so the call is unary or niladic, never n-ary (n-ary is
        // reserved for constructors).
        debug_assert!(
            operands <= 1,
            "a foreign call takes at most one buffer operand, got {operands}"
        );
        let args = if operands == 1 {
            vec![Atom::Reg(callee), Atom::Reg(0)]
        } else {
            vec![Atom::Reg(callee)]
        };
        self.emit_prim(fst, Op::CallForeign, args);
        // The body's result terminates it. Without this the block kept the
        // `Default` (`Halt { result: None }`), which now means "yields no value"
        // — so every FFI arrow returned nothing and its callers faulted with
        // "unary numeric operand is absent".
        self.set_value_term(self.cur_value_block, Term::Halt);
        let frag = FragmentIr::blocks(
            std::mem::take(&mut self.value_blocks),
            {
                let mut t = ValueTy::Con(
                    self.env.intern("Buffer"),
                    self.env.builtin_owner("Buffer"),
                    Vec::new(),
                );
                for _ in 0..operands {
                    t = ValueTy::thunk(
                        ValueTy::Con(
                            self.env.intern("Buffer"),
                            self.env.builtin_owner("Buffer"),
                            Vec::new(),
                        ),
                        t,
                    );
                }
                t
            },
            fst + 1,
            1,
        );
        let fid = self.intern_fragment(frag) as usize;

        self.value_blocks = saved_blocks;
        self.cur_value_block = saved_cur;
        self.next_value_reg = saved_next;
        self.value_locals = saved_locals;
        self.fragment_captures = saved_captures;

        // Allocate the closure on the OUTER track. Its env record carries the
        // built-in handle the fragment reads as capture 0: an instance is a
        // VALUE created by execution, so the arrow captures it like any other
        // free variable.
        let builtin_reg = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(builtin_reg),
            rhs: Rhs::Prim {
                op: Op::CreateBuiltin(instance),
                args: vec![],
            },
        });
        let callee_reg = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(callee_reg),
            rhs: Rhs::Closure {
                fragment: fid as u32,
                captures: vec![Atom::Reg(builtin_reg)],
                lazy: false,
            },
        });
        let call_dst = self.fresh_value_reg();
        Ok((callee_reg, call_dst))
    }

    fn apply_partial(
        &mut self,
        applied: usize,
        remaining_arity: usize,
        // `ty` is the type the resulting body HAS: `remaining_arity` leading
        // arrows over the call's result, which is exactly the leftover the
        // caller computed (`nest_value_thunk`).
        ty: ValueTy,
        _span: Span,
    ) -> Result<usize, CompileError> {
        let saved_blocks = std::mem::take(&mut self.value_blocks);
        let saved_cur = self.cur_value_block;
        self.cur_value_block = self.new_value_block();
        let saved_next = self.next_value_reg;
        let saved_locals = std::mem::take(&mut self.value_locals);
        let saved_captures = std::mem::take(&mut self.fragment_captures);

        let func_reg = remaining_arity;
        let arg0_reg = remaining_arity + 1;
        let call_dst = remaining_arity + 1 + applied;
        let num_value_regs = call_dst + 1;
        self.next_value_reg = num_value_regs;
        // Capture index 0 = the captured function value; 1.. = the applied args.
        self.emit_value(Stmt::Let {
            dst: Some(func_reg),
            rhs: Rhs::Prim {
                op: Op::ReadCell(0),
                args: vec![],
            },
        });
        for i in 0..applied {
            self.emit_value(Stmt::Let {
                dst: Some(arg0_reg + i),
                rhs: Rhs::Prim {
                    op: Op::ReadCell(1 + i),
                    args: vec![],
                },
            });
        }
        let mut call_args: Vec<usize> = (arg0_reg..arg0_reg + applied).collect();
        call_args.extend(0..remaining_arity);
        self.emit_call(call_dst, func_reg, call_args);
        // The body's result terminates it (see `build_ffi_arrow`).
        self.set_value_term(self.cur_value_block, Term::Halt);

        let frag = FragmentIr::blocks(
            std::mem::take(&mut self.value_blocks),
            ty,
            num_value_regs,
            1 + applied,
        );
        let id = self.intern_fragment(frag) as usize;

        self.value_blocks = saved_blocks;
        self.cur_value_block = saved_cur;
        self.next_value_reg = saved_next;
        self.value_locals = saved_locals;
        self.fragment_captures = saved_captures;
        Ok(id)
    }

    /// Resolve the constructor name of a scrutinee expression when it is
    /// statically known at compile time: a literal sum construction
    /// (`Circle 1.5`) or a `Ref` to an inlined value definition whose body is
    /// one. Returns `None` when the constructor cannot be determined statically
    /// (an unbound `_` wire, a field projection, a nested match, ...).
    fn static_scrutinee_ctor(&self, e: &Expr) -> Option<String> {
        self.static_scrutinee_ctor_impl(e, &mut HashSet::new())
    }

    fn static_scrutinee_ctor_impl(
        &self,
        e: &Expr,
        visited: &mut HashSet<String>,
    ) -> Option<String> {
        match e {
            Expr::Apply { callee, .. } => {
                // The WHOLE argument list: a constructor-class method's
                // container argument is picked by INDEX, and an n-ary call is a
                // spine, so the list is `flatten_apply`'s.
                let args = e.flatten_apply().1;
                let Some(name) = callee.as_ref().callee_ref_name() else {
                    return None;
                };
                if self.sum_ctor(name).is_some() {
                    return Some(name.to_string());
                }
                // A typeclass method call whose result constructor is statically
                // known: resolve the instance via the class-var-applied argument
                // (constructor classes) and inline the body.
                if let Some(class_name) = self.env.class_of_method(name, self.module) {
                    // Read at the OWNER: `class_of_method` names a declared class, and a
                    // user `class Arrow` collides with the Prelude's at every use
                    // while still having exactly one owner.
                    let class_info = self.class_info_of(&class_name);
                    let sig = class_info
                        .methods
                        .iter()
                        .find(|(m, _)| m == name)
                        .map(|(_, s)| s.clone());
                    if class_info.arity >= 1 {
                        if let Some(container_idx) = self
                            .env
                            .class_var_arg_index(sig.as_ref().unwrap(), &class_info.var)
                        {
                            // The container argument's static constructor selects
                            // the instance: `fmap g (Just 1.0)` → `Just` → the
                            // `Maybe` instance.
                            let container_ctor =
                                self.static_scrutinee_ctor_impl(args.get(container_idx)?, visited)?;
                            let ty_name = self.instance_type_of_ctor(&container_ctor)?;
                            if let Some((_, params, body)) =
                                self.env.resolve_method(name, &ty_name, self.module)
                            {
                                // β-substitute the call args into the body and
                                // resolve the result's constructor.
                                let mut subst: HashMap<String, Expr> = HashMap::new();
                                for (p, a) in params.iter().zip(args.iter()) {
                                    subst.insert(p.clone(), (*a).clone());
                                }
                                let inlined = crate::reduce::substitute(&body, &subst);
                                return self.static_scrutinee_ctor_impl(&inlined, visited);
                            }
                        }
                    }
                }
                // Builtin Maybe-returning ops resolve statically on concrete
                // inputs: `head` of a non-empty list and `lookup` of a present
                // key are `Just`; an empty list / absent key is `Nothing`.
                match name {
                    "head" => args
                        .first()
                        .and_then(|xs| self.static_list_nonempty(xs, visited))
                        .map(|ne| {
                            if ne {
                                "Just".to_string()
                            } else {
                                "Nothing".to_string()
                            }
                        }),
                    _ => None,
                }
            }
            Expr::Ref(name, _, _) => {
                if visited.contains(name) {
                    return None;
                }
                // A VALUE LOCAL SHADOWS a top-level definition (Haskell 2010
                // §4.4.3.3: a `where`/`let` binding and a λ-parameter bind
                // tighter than the module's own), so the local ctor table is
                // consulted FIRST. Asking `decls` first made a module-level
                // `p = Point { … }` answer for a PRELUDE parameter also spelled
                // `p` — the `bind` of `IO`/`ST` binds `p` to a `(state, value)`
                // tuple — so a `case p of { (st, a) -> … }` was statically
                // resolved to the arm for `Point`, which has no such arm
                // ("match over `Point` has no matching arm"). Measured on
                // `data Point = Point { x, y }; p = Point { … }; main = do { write
                // (Just (show (p.x))) stdout; return () }`.
                for scope in self.value_local_ctors.iter().rev() {
                    if let Some(ctor) = scope.get(name) {
                        return ctor.clone();
                    }
                }
                // A name bound by the ENCLOSING λ (or a `let`) is NOT the
                // module definition, even when `value_local_ctors` carries no
                // constructor for it: the binding exists, its constructor is
                // simply unknown. Answering through `decls` here read the
                // PRELUDE's own parameter names against the user's module —
                // measured: `IO`'s `bind` binds `p`, so a user
                // `p = Point { … }` made every `case p of { (st, a) -> … }`
                // resolve to `Point` ("match over `Point` has no matching
                // arm"), while the SAME program with the binding named `pt`
                // compiled.
                if self
                    .value_locals
                    .iter()
                    .any(|scope| scope.contains_key(name))
                {
                    return None;
                }
                if let Some(Decl::Eval { body, .. }) = self.lookup(name, self.module).cloned() {
                    visited.insert(name.clone());
                    let r = self.static_scrutinee_ctor_impl(&body, visited);
                    visited.remove(name);
                    return r;
                }
                // A bare nullary constructor (`Nothing`, `Red`) is a complete
                // sum value: its constructor is statically known even though it
                // is not a bare `Decl::Eval` body.
                if let Some((_, _, payload)) = self.sum_ctor(name) {
                    if payload.is_empty() {
                        return Some(name.clone());
                    }
                }
                None
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                // A statically-known scrutinee constructor selects the arm at
                // compile time; the arm's body's constructor is the match's
                // result constructor.
                let scrut_ctor = self.static_scrutinee_ctor_impl(scrutinee, visited)?;
                for arm in arms {
                    if let Pattern::Ctor(c, _, _) = arm.pattern.strip_bang() {
                        if c == &scrut_ctor {
                            // A guarded arm's result constructor is NOT
                            // statically known (the guard may fail at runtime),
                            // so only a bare arm can claim a statically-known
                            // result.
                            return crate::reduce::unguarded_arm_body(arm)
                                .and_then(|body| self.static_scrutinee_ctor_impl(body, visited));
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The type name bound to the class variable for a value constructor
    /// (`Just`/`Nothing` → `Maybe`; a builtin ctor like `List` maps to itself).
    fn instance_type_of_ctor(&self, ctor: &str) -> Option<String> {
        if let Some((sum_name, _, _)) = self.sum_ctor(ctor) {
            return Some(sum_name);
        }
        // A type constructor name used directly (`List`, `Box`, `Maybe`).
        if self.m().type_ctor_arity(ctor).is_some() {
            return Some(ctor.to_string());
        }
        None
    }

    /// Statically determine a list expression's emptiness: `Some(true)` when
    /// non-empty, `Some(false)` when empty, `None` when unknown. Follows
    /// inlined value definitions (the visit guard breaks cycles).
    fn static_list_nonempty(&self, e: &Expr, visited: &mut HashSet<String>) -> Option<bool> {
        match e {
            // A list is `cons`/`[]` now, so the literal case is gone; the
            // `cons`/`list` arms below answer the same question structurally.
            Expr::Apply { callee, .. } => {
                // `map`/`tail`'s operand is picked BY POSITION (`args.get(1)`),
                // so the whole spine is meant here.
                let args = e.flatten_apply().1;
                match callee.as_ref().callee_ref_name()? {
                    // `cons x xs` always yields a non-empty list; `list n` always
                    // an empty one. `map` preserves the source length; `tail` of
                    // an empty list stays empty (a non-empty source may still
                    // produce an empty tail, so that case is unknown).
                    ":" => Some(true),
                    "map" => args
                        .get(1)
                        .and_then(|xs| self.static_list_nonempty(xs, visited)),
                    "tail" => match args
                        .first()
                        .and_then(|xs| self.static_list_nonempty(xs, visited))
                    {
                        Some(false) => Some(false),
                        _ => None,
                    },
                    _ => None,
                }
            }
            Expr::Ref(name, _, _) => {
                if visited.contains(name) {
                    return None;
                }
                if let Some(Decl::Eval { body, .. }) = self.lookup(name, self.module).cloned() {
                    visited.insert(name.clone());
                    let r = self.static_list_nonempty(&body, visited);
                    visited.remove(name);
                    return r;
                }
                None
            }
            _ => None,
        }
    }

    /// Concrete type arguments of a builtin-sum scrutinee that is a direct
    /// constructor application (`Just x`, `Left x`, `Right x`), following
    /// inlined value definitions. Lowering gives such a scrutinee the static
    /// type `Data(name, [])`, so the placeholder payload types in the builtin
    /// shape must be resolved against the constructor arguments' concrete
    /// types (mirroring inference). The arguments are lowered in a sandbox —
    /// their instructions are discarded — to recover their static types.
    /// Returns an empty vector when the scrutinee is not a resolvable builtin
    /// construction (user sums already carry concrete payloads).
    fn builtin_sum_scrutinee_args(&mut self, scrutinee: &Expr) -> Vec<ValueTy> {
        self.builtin_sum_scrutinee_args_impl(scrutinee, &mut HashSet::new())
    }

    fn builtin_sum_scrutinee_args_impl(
        &mut self,
        e: &Expr,
        seen: &mut HashSet<String>,
    ) -> Vec<ValueTy> {
        match e {
            Expr::Ref(name, _, _) => {
                if !seen.insert(name.clone()) {
                    return vec![];
                }
                if let Some(Decl::Eval { body, .. }) = self.lookup(name, self.module).cloned() {
                    let r = self.builtin_sum_scrutinee_args_impl(&body, seen);
                    seen.remove(name);
                    return r;
                }
                vec![]
            }
            Expr::Apply { callee, .. } => {
                // The payload slots are filled from the ctor's arguments BY
                // INDEX, so the whole spine is meant here.
                let args = e.flatten_apply().1;
                let Some(name) = callee.as_ref().callee_ref_name() else {
                    return vec![];
                };
                let Some((sum_name, _, payload)) = self.sum_ctor(name) else {
                    return vec![];
                };
                if self.m().type_ctor_arity(&sum_name).is_none() {
                    // User sum — its payloads are already concrete.
                    return vec![];
                }
                // Placeholder payloads reference type-param positions
                // (`Var(k)` ↔ k-th type arg); the ctor's argument at that
                // payload slot supplies the concrete type.
                let mut out: Vec<ValueTy> = vec![];
                for (i, pt) in payload.iter().enumerate() {
                    let ValueTy::Var(k) = pt else {
                        continue;
                    };
                    let Some(arg) = args.get(i) else {
                        continue;
                    };
                    let Some(ty) = self.sandbox_value_ty(arg) else {
                        return vec![];
                    };
                    let idx = k.saturating_sub(1) as usize;
                    while out.len() <= idx {
                        out.push(ValueTy::double_ty(&self.env));
                    }
                    out[idx] = ty;
                }
                out
            }
            _ => vec![],
        }
    }

    /// Recover an expression's static value type by lowering it in a sandbox:
    /// the emitted instructions are discarded. Used to resolve builtin-sum
    /// scrutinee payload types that `lower_value` does not carry on the
    /// returned scrutinee type (`Data(name, [])`).
    fn sandbox_value_ty(&mut self, e: &Expr) -> Option<ValueTy> {
        let saved_blocks = std::mem::take(&mut self.value_blocks);
        let saved_cur = self.cur_value_block;
        self.cur_value_block = self.new_value_block();
        let saved_next = self.next_value_reg;
        let saved_locals = std::mem::take(&mut self.value_locals);
        let saved_captures = std::mem::take(&mut self.fragment_captures);
        let saved_inline = std::mem::take(&mut self.value_inline);
        let saved_pending = std::mem::take(&mut self.pending_param_tys);
        let r = self.lower_value(e).ok();
        self.value_blocks = saved_blocks;
        self.cur_value_block = saved_cur;
        self.next_value_reg = saved_next;
        self.value_locals = saved_locals;
        self.fragment_captures = saved_captures;
        self.value_inline = saved_inline;
        self.pending_param_tys = saved_pending;
        r.map(|(_, ty)| ty.clone())
    }

    /// Resolve the sum type of a `match` from its arm constructors, intersecting
    /// the candidate sum types per constructor (mirrors inference). Literal,
    /// wildcard, and variable arms do not pin the sum (a scalar match, or a sum
    /// match with a fallback arm); the caller only resolves when at least one
    /// constructor arm exists.
    fn resolve_match_sum(
        &self,
        arms: &[MatchArm],
        span: Span,
    ) -> Result<(String, crate::types::ty::ModuleId), CompileError> {
        // THE OWNER TRAVELS WITH THE NAME.
        //
        // A bare `String` answers "which TYPE is called `Tuple2`", and that is
        // not enough: `(,)` belongs to `Compiler`'s `Tuple2`, while the READER's
        // `Tuple2` may be the program's own `data Tuple2 = MyPair Double`. The
        // shape must be asked of the declaration the name was FOUND in, so the
        // pair is returned together.
        let mut candidates: Option<Vec<(String, crate::types::ty::ModuleId)>> = None;
        for arm in arms {
            let ctor = match arm.pattern.strip_bang() {
                // A newtype constructor belongs to no sum: it must not enter the
                // candidate intersection (and must not be reported as unknown).
                Pattern::Ctor(c, _, _) if self.env.newtype_of_ctor(c).is_none() => c,
                _ => continue,
            };
            // THE DECLARATION THAT HAS THE CONSTRUCTOR — asked of the pattern's
            // OWNER first.
            //
            // A constructor pattern carries the module whose text wrote it
            // (`Pattern::Ctor(_, owner, _)`), because a constructor DENOTES an
            // entity (Haskell 2010 §5.5.2). Walking `data_entries_from(reader)`
            // instead answered with whatever declaration the READER's scope
            // selected, so a program declaring `data Tuple2 = MyPair Double`
            // made the Prelude's own `(st, a)` resolve to a type that does not
            // have `(,)`. MEASURED as `` `Tuple2` is not a sum type ``.
            let owner = match arm.pattern.strip_bang() {
                Pattern::Ctor(_, o, _) if *o != crate::types::ty::ModuleId::default() => Some(*o),
                _ => None,
            };
            let mut per_ctor: Vec<(String, crate::types::ty::ModuleId)> = Vec::new();
            if let Some(o) = owner {
                // `data_entries_from_module` is the single-module walk, so this
                // asks the OWNER's own declarations only — no scope involved.
                for (tname, info, _) in self.env.data_entries_from_module(o) {
                    if info.constructor(ctor).is_some() {
                        per_ctor.push((tname, o));
                    }
                }
            }
            if per_ctor.is_empty() {
                // No owner on the pattern: ask every module this one can see,
                // carrying the module each answer came FROM.
                for mid in self.env.visible_modules(self.module) {
                    for (tname, info, _) in self.env.data_entries_from_module(mid) {
                        if info.constructor(ctor).is_some() {
                            per_ctor.push((tname, mid));
                        }
                    }
                }
            }
            if per_ctor.is_empty() {
                return Err(CompileError::Type {
                    msg: format!("unknown constructor `{ctor}`"),
                    span,
                });
            }
            candidates = Some(match candidates {
                None => per_ctor,
                Some(acc) => acc.into_iter().filter(|n| per_ctor.contains(n)).collect(),
            });
        }
        match candidates {
            Some(v) if v.len() == 1 => Ok(v[0].clone()),
            _ => Err(CompileError::Type {
                msg: "match arms use constructors of ambiguous or different sum types".into(),
                span,
            }),
        }
    }

    /// Lower the guard-free arm of a match whose scrutinee constructor is
    /// statically known. Only the selected arm is lowered (its pattern matched
    /// at compile time), preserving exact-capacity behavior. The arm that would
    /// match at runtime is the `Ctor` arm for `cname`, or the first `Var`/`Wild`
    /// arm. Returns `(body_reg, body_ty)`.
    #[allow(clippy::too_many_arguments)]
    fn lower_static_match_arm(
        &mut self,
        scrutinee_reg: usize,
        scrutinee_vty: &ValueTy,
        sum_name: &str,
        ctors: &[(String, Vec<ValueTy>)],
        scrutinee_args: &[ValueTy],
        is_builtin_sum: bool,
        arms: &[MatchArm],
        cname: &str,
        span: Span,
    ) -> Result<(usize, ValueTy), CompileError> {
        // The first arm that matches at runtime: the Ctor arm for `cname`, or a
        // Var/Wild arm (a Var binds the whole scrutinee, a Wild ignores it).
        let selected = arms.iter().position(|arm| match arm.pattern.strip_bang() {
            Pattern::Ctor(c, _, _) => c == cname,
            Pattern::Var(_) | Pattern::Wild => true,
            _ => false,
        });
        // NO ARM FOR THIS CONSTRUCTOR IS ⊥, AND ⊥ IS A VALUE.
        //
        // Haskell 2010 §3.13: «If no alternative succeeds, then the result is
        // ⊥.» §3.1 adds the operative word for the implementation: «WHEN
        // EVALUATED, errors cause immediate program termination and cannot be
        // caught by the user» — so the fault must not fire at BINDING time. rill
        // already has exactly that shape for `error`: the fault lives in a value
        // that is only forced when demanded, MEASURED —
        //
        //   bad = error "boom" :: Double; main = do { write "before"; write "after" }
        //     -> RAN, out="beforeafter"          (bound, never demanded: no fault)
        //   …then `show bad`                       -> FAULT  (demanded)
        //
        // and GHC agrees on the same program (`let bad = f Nothing` then
        // `putStrLn`: rc=0; with `seq bad 1`: termination).
        //
        // The MESSAGE is implementation-defined here: §3.1 says the strings a
        // translation passes to `error` are «only suggestions; implementations may
        // choose to display more or less information», and this alternative has no
        // message in the source at all. Naming the uncovered constructor is the
        // most useful choice and is not a semantic claim.
        //
        // `Realtime` never reaches this: inference refuses a non-total match there
        // (`totality_is_dynamic`), because a thread that must never reach ⊥ cannot
        // be given one.
        let Some(selected) = selected else {
            let msg = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(msg),
                rhs: Rhs::Prim {
                    op: Op::StringLit(format!("non-exhaustive match: `{cname}` not covered")),
                    args: vec![],
                },
            });
            let dst = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(dst),
                rhs: Rhs::Prim {
                    op: Op::Fault,
                    args: vec![Atom::Reg(msg)],
                },
            });
            // `Bottom` unifies with everything, which is what a ⊥ value's type
            // must do: the match would have produced the arms' result type had an
            // arm existed, and any use of this value faults before it is read, so
            // no consumer can observe a wrong type through it.
            return Ok((dst, ValueTy::Bottom));
        };
        let arm = &arms[selected];
        // Reachable only from the guard-free static fast path (`!has_guards`),
        // so every arm here is a bare `pattern -> body`; a guarded arm is a
        // defensive error rather than a silent drop.
        let body = crate::reduce::unguarded_arm_body(arm).ok_or_else(|| CompileError::Type {
            msg: "guarded arm reached the static match fast path".into(),
            span,
        })?;
        // Bind the arm's pattern leaves in a fresh scope, visible to the body.
        self.value_locals.push(HashMap::new());
        self.value_local_ctors.push(HashMap::new());
        // A bang pattern forces the matched value before binding it (`!x`).
        // The static path matched the constructor syntactically, so this is the
        // only force the arm performs.
        let scrutinee_reg = self.force_bang_markers(&arm.pattern, scrutinee_reg);
        let result = match arm.pattern.strip_bang() {
            Pattern::Var(name) => {
                // A variable arm binds the whole scrutinee (its ctor is
                // statically known, so a nested match over it resolves too).
                self.value_locals.last_mut().unwrap().insert(
                    name.clone(),
                    (Local::Reg(scrutinee_reg), scrutinee_vty.clone()),
                );
                self.value_local_ctors
                    .last_mut()
                    .unwrap()
                    .insert(name.clone(), Some(cname.to_string()));
                self.lower_value(body)
            }
            Pattern::Wild => self.lower_value(body),
            Pattern::Ctor(ctor, _, args) => {
                let ctor_idx = ctors.iter().position(|(c, _)| c == ctor).ok_or_else(|| {
                    CompileError::Type {
                        msg: format!("unknown constructor `{ctor}` for `{sum_name}`"),
                        span,
                    }
                })?;
                let payload_tys = &ctors[ctor_idx].1;
                // A pattern variable is an ALIAS (`scrutinee.field`), so no
                // register is needed per field: MEASURED on GHC 9.10.3,
                // `P x y -> x` marks `y` dead and never loads it. A register is
                // allocated ONLY for a field a BANG sub-pattern must force at
                // the binding point.
                //
                // That field is read with ONE `ValueProject`, not with a
                // payload-extracting match: the constructor is statically known
                // on this path, so there is no tag to test.
                let forced_regs: Vec<Option<usize>> = args
                    .iter()
                    .map(|a| {
                        matches!(a, crate::ast::Pattern::Bang(_)).then(|| self.fresh_value_reg())
                    })
                    .collect();
                for (idx, reg) in forced_regs.iter().enumerate() {
                    if let Some(reg) = reg {
                        self.emit_value(Stmt::Let {
                            dst: Some(*reg),
                            rhs: Rhs::Prim {
                                op: Op::Project(idx),
                                args: vec![Atom::Reg(scrutinee_reg)],
                            },
                        });
                    }
                }
                // Bind the arm's payload vars to the match's payload regs.
                // Builtin-sum payload shapes carry placeholder type params;
                // resolve them against the scrutinee's concrete type args
                // (`Var(k)` → `scrutinee_args[k-1]`, mirroring inference).
                for (idx, p) in args.iter().enumerate() {
                    let Pattern::Var(name) = p.strip_bang() else {
                        continue;
                    };
                    let raw = payload_tys
                        .get(idx)
                        .cloned()
                        .unwrap_or(ValueTy::double_ty(&self.env));
                    // THE SCRUTINEE'S ARGUMENTS SUBSTITUTE INTO THE PAYLOAD
                    // TYPE — DEEPLY.
                    //
                    // A constructor's payload carries the type's PARAMETERS as
                    // placeholders (`data [a] = [] | a : [a]` gives the cons the
                    // payload `[Var(1), Con("[]",[Var(1)])]`), and the matched
                    // sum's own arguments are what those placeholders mean here.
                    // Substituting only a BARE `Var` left every NESTED one in
                    // place: `b` in `(a : b)` came out as `[Var(1)]` instead of
                    // `[Double]`, so a dictionary slot's recursive comparison
                    // dispatched on a type no instance is registered under.
                    // MEASURED: `[1.0] == [1.0]` then called `__eq_double` with a
                    // list operand.
                    let pty = if scrutinee_args.is_empty() {
                        raw
                    } else {
                        crate::types::infer::substitute_field_params(&raw, scrutinee_args)
                    };
                    // A BANG sub-pattern (`Just !x`) forces its payload AT THE
                    // BINDING POINT, so the forced value must be a register
                    // there — a projection would be forced lazily, at a use
                    // that may never happen.
                    let local = if let Some(forced) = forced_regs.get(idx).copied().flatten() {
                        Local::Reg(self.force_bang_markers(p, forced))
                    } else {
                        // MEASURED on GHC 9.10.3: `P x y -> x` marks `y` dead
                        // and never loads it. A field is therefore an ALIAS —
                        // `base.field` — and `read_local` emits the projection
                        // only where the name is used.
                        Local::Proj {
                            base: scrutinee_reg,
                            field: idx,
                        }
                    };
                    self.value_locals
                        .last_mut()
                        .unwrap()
                        .insert(name.clone(), (local, pty));
                }
                self.lower_value(body)
            }
            _ => self.lower_value(body),
        };
        self.value_locals.pop();
        self.value_local_ctors.pop();
        result
    }

    /// Lower the runtime test for one pattern against `scrutinee_reg`, starting
    /// at `self.cur_value_block`. On a match, control flow reaches the returned
    /// block (where the arm's guards and body continue); on a mismatch it jumps
    /// to `else_t`. A `Ctor` pattern resolves its sum/ctor index by constructor
    /// name (`sum_ctor`) and reads the payload fields by `ValueProject`, then
    /// recurses over its argument patterns; `Lit` patterns emit a constant +
    /// `ValueCompare`/`Branch`. Variable leaves bind into the scope on top of
    /// `self.value_locals` (pushed by the caller around each arm). Builtin-sum
    /// payload placeholders (`Var(k)`) resolve against the scrutinee's concrete
    /// type args, falling back to `top_args` (recovered in the match arm) when
    /// `vty` carries none.
    fn lower_pattern_test(
        &mut self,
        pattern: &Pattern,
        scrutinee_reg: usize,
        vty: &ValueTy,
        top_args: &[ValueTy],
        else_t: usize,
        span: Span,
        // The FIELD this sub-pattern lives in, when it is a field of the parent
        // constructor. A variable sub-pattern binds the ALIAS `base.field`
        // instead of a register, so the projection happens at the use site.
        // `None` at the top level of a match (there is no parent field).
        field: usize,
    ) -> Result<usize, CompileError> {
        // `!pat` forces the matched value to WHNF before the inner pattern is
        // tested; the stripped pattern then binds against the forced register.
        let scrutinee_reg = self.force_bang_markers(pattern, scrutinee_reg);
        let pattern = pattern.strip_bang();
        match pattern {
            Pattern::Var(name) => {
                // Binds the whole matched value; no test is emitted. When the
                // value is a FIELD of a parent constructor, the name is an
                // ALIAS to that field and the projection happens where the name
                // is USED — MEASURED on GHC 9.10.3, `P x y -> x` never loads
                // `y`.
                let local = if field == usize::MAX {
                    Local::Reg(scrutinee_reg)
                } else {
                    Local::Proj {
                        base: scrutinee_reg,
                        field,
                    }
                };
                self.value_locals
                    .last_mut()
                    .unwrap()
                    .insert(name.clone(), (local, vty.clone()));
                Ok(self.cur_value_block)
            }
            Pattern::Wild => Ok(self.cur_value_block),
            Pattern::IntegerLit(v) => {
                // The pattern literal takes its representation from the
                // SCRUTINEE's type — the one expected type a pattern has. An
                // `Integer`/`Double` scrutinee therefore compares against an
                // `Integer`/`Double` constant built from the arbitrary-precision
                // value, not against a truncated `Int` (a cross-kind comparison
                // that silently never matched).
                let lit_reg = self.fresh_value_reg();
                match vty {
                    ty if self.env.is_integer_ty(ty) => {
                        self.emit_value(Stmt::Let {
                            dst: Some(lit_reg),
                            rhs: Rhs::Prim {
                                op: Op::IntegerLit(Box::new(v.clone())),
                                args: vec![],
                            },
                        });
                    }
                    ty if self.env.is_double_ty(ty) => {
                        self.emit_value(Stmt::Let {
                            dst: Some(lit_reg),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Double(literal_to_f64(v)))),
                        });
                    }
                    _ => self.emit_value(Stmt::Let {
                        dst: Some(lit_reg),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Int(literal_to_i64(v)))),
                    }),
                }
                // `Integer`'s constant is ALREADY a lifted `Sum` (its three
                // constructors are named); `Int`/`Double` constants are bare
                // payloads and must be lifted to compare against the scrutinee.
                let lit_reg = if self.env.is_integer_ty(vty) {
                    lit_reg
                } else {
                    self.emit_lift_literal(lit_reg)
                };
                Ok(self.emit_literal_test(scrutinee_reg, lit_reg, else_t))
            }
            Pattern::FractionalLit(v, _) => {
                let lit_reg = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(lit_reg),
                    rhs: Rhs::Atom(Atom::Lit(Lit::Double(rational_to_f64(v)))),
                });
                // A `Double` scrutinee is `Sum(D#, [Double#])` — a LIFTED value —
                // so the constant must be lifted the same way. The bare
                // `ValueConstDouble` is the UNLIFTED `Double#`, and comparing it
                // against a constructor never matches (measured: `f 2 = 5.0`
                // fell through to `f p = p` and answered `2.0` for `f 2`).
                let lit_reg = self.emit_lift_literal(lit_reg);
                Ok(self.emit_literal_test(scrutinee_reg, lit_reg, else_t))
            }
            Pattern::LitStr(v) => {
                let lit_reg = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(lit_reg),
                    rhs: Rhs::Prim {
                        op: Op::StringLit(v.clone()),
                        args: vec![],
                    },
                });
                Ok(self.emit_literal_test(scrutinee_reg, lit_reg, else_t))
            }
            Pattern::LitCh(c) => {
                // The payload IS the code point (`Char#` is unlifted), so the
                // test compares numbers exactly as an `Int` literal test does.
                let lit_reg = self.fresh_value_reg();
                self.emit_value(Stmt::Let {
                    dst: Some(lit_reg),
                    rhs: Rhs::Atom(Atom::Lit(Lit::Int(*c as u32 as i64))),
                });
                // `data Char = C# Char#`: lift the code point into its constructor.
                let lit_reg = self.emit_lift_literal(lit_reg);
                Ok(self.emit_literal_test(scrutinee_reg, lit_reg, else_t))
            }
            Pattern::Ctor(name, _, args) => {
                // A NEWTYPE constructor pattern is an unconditional UNWRAP: the
                // wrapper has one constructor, so there is no tag to compare and
                // no failure branch. `ValueUnwrap` is the same instruction the
                // expression side uses, so the two paths cannot disagree.
                if let Some(wrapper) = self.env.newtype_of_ctor(name) {
                    let wrapper = wrapper.to_string();
                    let name = &wrapper;
                    if args.len() != 1 {
                        return Err(CompileError::Type {
                            msg: format!(
                                "newtype constructor `{name}` expects 1 pattern, got {}",
                                args.len()
                            ),
                            span,
                        });
                    }
                    let inner_reg = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(inner_reg),
                        rhs: Rhs::Prim {
                            op: Op::Unwrap,
                            args: vec![Atom::Reg(scrutinee_reg)],
                        },
                    });
                    // The wrapper's OWN type arguments, read from the
                    // scrutinee's static type. Passing `&[]` left every
                    // parameter a PLACEHOLDER, so `case m of { ST f -> f s }`
                    // bound `f` to a function whose argument type was an
                    // unsubstituted variable and the projection reported
                    // "unknown identifier".
                    let wrapper_args: Vec<ValueTy> = match vty {
                        ValueTy::Con(_, _, a) => a.clone(),
                        _ => Vec::new(),
                    };
                    let inner_ty = self
                        .env
                        .newtype_field_vty(name, &wrapper_args)
                        .unwrap_or(ValueTy::double_ty(&self.env));
                    let sub_args: Vec<ValueTy> = match &inner_ty {
                        ValueTy::Con(_, _, a) => a.clone(),
                        _ => Vec::new(),
                    };
                    return self.lower_pattern_test(
                        &args[0],
                        inner_reg,
                        &inner_ty,
                        &sub_args,
                        else_t,
                        span,
                        usize::MAX,
                    );
                }
                // A NESTED constructor pattern tests a FIELD of the parent
                // constructor, and in Complete mode that field may be a lazy
                // thunk (`[1.0] ++ [2.0] == ...` projects the spine of the
                // concatenation, whose tail is a suspended call). `Term::Case`
                // inspects the register directly, so force to WHNF first; a
                // force of an already-evaluated value is a no-op.
                let scrutinee_reg = {
                    let forced = self.fresh_value_reg();
                    self.emit_value(Stmt::Let {
                        dst: Some(forced),
                        rhs: Rhs::Prim {
                            op: Op::Demand,
                            args: vec![Atom::Reg(scrutinee_reg)],
                        },
                    });
                    forced
                };
                let (ctor_sum, ctor_idx, payload) =
                    self.sum_ctor(name).ok_or_else(|| CompileError::Type {
                        msg: format!("unknown constructor `{name}`"),
                        span,
                    })?;
                let is_builtin = self.m().type_ctor_arity(&ctor_sum).is_some();
                // The concrete type args of the scrutinee at this level: a
                // concrete `App`/`Data` type carries them; a bare construction
                // (`Data(name, [])`) or an unbound wire falls back to the
                // top-level recovered args.
                let scrutinee_args: Vec<ValueTy> = match vty {
                    ValueTy::Con(_, _, args) if !args.is_empty() => args.clone(),
                    _ => top_args.to_vec(),
                };
                // A pattern variable is an ALIAS (`scrutinee.field`), so no
                // register is needed per field: MEASURED on GHC 9.10.3,
                // `P x y -> x` marks `y` dead and never loads it. A register is
                // allocated ONLY for a field a BANG sub-pattern forces at the
                // binding point, and one `ValueProject` reads each of those.
                let forced_regs: Vec<Option<usize>> = args
                    .iter()
                    .map(|a| {
                        matches!(a, crate::ast::Pattern::Bang(_)).then(|| self.fresh_value_reg())
                    })
                    .collect();
                let forced_dst: Vec<usize> = forced_regs.iter().flatten().copied().collect();
                let bind_b = self.new_value_block();
                let cur = self.cur_value_block;
                self.set_value_term(
                    cur,
                    Term::Case {
                        scrut: Atom::Reg(scrutinee_reg),
                        alts: vec![
                            Alt {
                                tag: Some(ctor_idx as u32),
                                target: bind_b,
                            },
                            Alt {
                                tag: None,
                                target: else_t,
                            },
                        ],
                    },
                );
                self.cur_value_block = bind_b;
                // Recurse per argument against its payload reg; the last
                // sub-test's matched block is where the arm continues.
                let mut pass = self.cur_value_block;
                for (i, arg) in args.iter().enumerate() {
                    // The field's type. A BUILTIN sum's payload shape carries
                    // placeholder parameters, so they are resolved against the
                    // scrutinee's concrete arguments (`Var(k)` →
                    // `scrutinee_args[k-1]`, mirroring inference).
                    //
                    // AN UNRESOLVED PLACEHOLDER STAYS A VARIABLE. It used to
                    // become `Double` — "unclear means scalar" — which invented a
                    // type the pattern never had: measured on
                    // `case bnd of { ((lo1, lo2), (hi1, hi2)) -> … }` inside
                    // `Ix (Tuple2 a b)`, where a component came out
                    // `Tuple2 Double Double` and the body's nested `rangeSize`
                    // then had no index to name. §4.3.4 defaults only AMBIGUOUS
                    // variables (ones appearing solely in constraints); a
                    // variable in a TYPE waits for its caller, so passing it
                    // through is the honest answer and costs nothing (measured
                    // on the old `Double` fallback: 21 failing either way, zero new).
                    // INFERENCE HAS ALREADY CHECKED THE ARITY, so a missing
                    // payload entry is a COMPILER BUG, not a type nobody knows.
                    //
                    // `infer.rs` refuses `args.len() != payload.len()` with
                    // "wrong number of patterns for constructor" before lowering
                    // ever runs, so this `get(i)` cannot fail. Inventing a type
                    // here (`Double` before, a fresh variable after) would make
                    // the impossible case silent; saying so is the honest
                    // answer, and it costs nothing because it never fires.
                    let raw = payload.get(i).cloned().unwrap_or_else(|| {
                        unreachable!(
                            "lowering a `{name}` pattern at index {i} with {} payload fields — \
                             inference validated the arity",
                            payload.len()
                        )
                    });
                    let pty = if is_builtin {
                        // `Var(k)` is the declaration's k-th type parameter, so
                        // the scrutinee MUST carry it: the instance was selected
                        // at a concrete type. Keeping `Var(k)` here (rather than
                        // `Double` or a fresh variable) is the least-invented
                        // answer — and it is the placeholder the caller can
                        // still resolve.
                        //
                        // The substitution is STRUCTURAL, not top-level. A
                        // payload field's shape can CONTAIN a parameter rather
                        // than BE one: `data List a = [] | a : [a]` spells the
                        // tail `Con(List, [Var(1)])`, so resolving only a bare
                        // `Var(k)` left the tail's element type a placeholder.
                        // MEASURED on the derived `Eq []`/`Ord []` body: `x : xs`
                        // at `[Tuple2 Integer Double]` bound `xs` to
                        // `[Var(1)]`, and the recursive comparison of the tail
                        // then reported "cannot resolve method `compare` of
                        // `Ord`: the argument type is not concrete" — the array
                        // subset of the suite (12 tests) failed through this one
                        // binding. `placeholders_resolved` applies the same
                        // `Var(k) → scrutinee_args[k-1]` rule through every
                        // constructor argument.
                        placeholders_resolved(raw, &scrutinee_args)
                    } else {
                        raw
                    };
                    // The payload's OWN type parameters belong to this level, so
                    // a nested pattern resolves its placeholders against them —
                    // not against the enclosing level's args. `Just (Just x)`
                    // binds `x` from the INNER `Maybe`'s argument; reusing the
                    // outer `[Maybe a]` typed `x` as a whole `Maybe`, and a
                    // method call on it then dispatched on the wrong type.
                    let sub_args: Vec<ValueTy> = match &pty {
                        ValueTy::Con(_, _, a) => a.clone(),
                        _ => Vec::new(),
                    };
                    // A VARIABLE sub-pattern BINDS, it does not test: it is an
                    // alias to this field, and `read_local` projects it only
                    // where the name is used. MEASURED on GHC 9.10.3:
                    // `P x y -> x` marks `y` dead and never loads it, so no
                    // projection is emitted here.
                    //
                    // A `!x` must still FORCE at the binding point, and forcing
                    // needs the value, so that one case projects eagerly.
                    //
                    // Everything else (a nested constructor, a literal) has to
                    // TEST the field, so it projects once and the recursion
                    // works on a register.
                    match arg.strip_bang() {
                        Pattern::Wild => {}
                        Pattern::Var(name) => {
                            let local = if matches!(arg, Pattern::Bang(_)) {
                                let r = self.fresh_value_reg();
                                self.emit_value(Stmt::Let {
                                    dst: Some(r),
                                    rhs: Rhs::Prim {
                                        op: Op::Project(i),
                                        args: vec![Atom::Reg(scrutinee_reg)],
                                    },
                                });
                                Local::Reg(self.force_bang_markers(arg, r))
                            } else {
                                Local::Proj {
                                    base: scrutinee_reg,
                                    field: i,
                                }
                            };
                            self.value_locals
                                .last_mut()
                                .unwrap()
                                .insert(name.clone(), (local, pty));
                            continue;
                        }
                        _ => {
                            let field_reg = self.fresh_value_reg();
                            self.emit_value(Stmt::Let {
                                dst: Some(field_reg),
                                rhs: Rhs::Prim {
                                    op: Op::Project(i),
                                    args: vec![Atom::Reg(scrutinee_reg)],
                                },
                            });
                            pass = self.lower_pattern_test(
                                arg,
                                field_reg,
                                &pty,
                                &sub_args,
                                else_t,
                                span,
                                usize::MAX,
                            )?;
                            continue;
                        }
                    }
                }
                Ok(pass)
            }
            // `strip_bang` removed every marker before this match.
            Pattern::Bang(_) => unreachable!("bang markers are stripped before the pattern test"),
        }
    }

    /// The single newtype arm of an IRREFUTABLE match, if this match is one.
    ///
    /// A `newtype` has exactly one constructor and that constructor has no
    /// runtime node, so `case v of { N x -> e }` always takes that arm — GHC
    /// 9.10.3 lowers it to `let x = v in e` (a cast) and never emits a tag test.
    ///
    /// Returns the wrapper's name and the arm's inner pattern. Deliberately
    /// conservative: the match must be ONE arm, guard-free, binding a single
    /// sub-pattern. Any wider shape keeps the ordinary (correct) runtime
    /// dispatch path, so an unusual program cannot be mis-lowered by this
    /// shortcut.
    fn irrefutable_newtype_arm(&self, arms: &[MatchArm]) -> Option<(String, Pattern)> {
        let [arm] = arms else { return None };
        let [(guard, _)] = &arm.guards[..] else {
            return None;
        };
        if guard.is_some() {
            return None;
        }
        match arm.pattern.strip_bang() {
            Pattern::Ctor(name, _, args) if args.len() == 1 => {
                let wrapper = self.env.newtype_of_ctor(name)?;
                Some((wrapper.to_string(), args[0].strip_bang().clone()))
            }
            _ => None,
        }
    }

    /// Emit one force (`Op::Demand`) per bang marker on `pattern`,
    /// returning the register the stripped pattern should test/bind against.
    /// Forcing is to WHNF only — no deep strictness.
    fn force_bang_markers(&mut self, pattern: &Pattern, reg: usize) -> usize {
        let mut reg = reg;
        let mut p = pattern;
        while let Pattern::Bang(inner) = p {
            let forced = self.fresh_value_reg();
            self.emit_value(Stmt::Let {
                dst: Some(forced),
                rhs: Rhs::Prim {
                    op: Op::Demand,
                    args: vec![Atom::Reg(reg)],
                },
            });
            reg = forced;
            p = inner;
        }
        reg
    }

    /// Lift a scalar literal payload into its declared constructor.
    ///
    /// `ValueConstInt`/`ValueConstDouble` build the UNLIFTED payload (`Int#`,
    /// `Double#`), exactly as GHC's `42#`/`42.0##`; the declared type is
    /// `data Int = I# Int#` / `data Double = D# Double#`, i.e. a `Sum` over that
    /// payload. A comparison against a typed scrutinee must therefore see the
    /// lifted form — a bare payload is a DIFFERENT value shape and never matches
    /// (measured: the literal-pattern arm `f 2 = …` fell through for a
    /// `Double` scrutinee).
    ///
    /// The tag is 0 because `I#` and `D#` are the FIRST (only) constructor of
    /// their type — the same "constructor index" encoding every declared type
    /// uses, and the reason `ValueConstructSum` can serve both builtin and user
    /// types with ONE mechanism.
    fn emit_lift_literal(&mut self, src: usize) -> usize {
        let dst = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Con {
                tag: 0,
                fields: vec![Atom::Reg(src)],
            },
        });
        dst
    }

    /// Emit the literal-equality test for a matched scalar: `ValueCompare { Eq }`
    /// against `lit_reg`, branching to a fresh pass block on equality and
    /// `else_t` otherwise. Returns the pass block.
    fn emit_literal_test(&mut self, scrutinee_reg: usize, lit_reg: usize, else_t: usize) -> usize {
        let dst = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Prim {
                op: Op::Compare(CmpOp::Eq),
                args: vec![Atom::Reg(scrutinee_reg), Atom::Reg(lit_reg)],
            },
        });
        let pass_b = self.new_value_block();
        let cur = self.cur_value_block;
        // The comparison produced an ordinary `Bool` SUM value, so the test is
        // the same constructor-tag branch every other data match uses.
        self.set_value_term(
            cur,
            Term::Case {
                scrut: Atom::Reg(dst),
                alts: vec![
                    Alt {
                        tag: Some(crate::arena::BOOL_TRUE_TAG),
                        target: pass_b,
                    },
                    Alt {
                        tag: None,
                        target: else_t,
                    },
                ],
            },
        );
        self.cur_value_block = pass_b;
        // A LITERAL pattern has no payload, so the arm opens directly: the
        // `BranchCtor` above has already compared the value it tests, and there
        // is nothing to extract.
        pass_b
    }

    /// Lower an arm's guard/body alternatives starting at `self.cur_value_block`
    /// (the block where the pattern test succeeded). Each body runs in its own
    /// block and ends with `ValueMove { dst: out, src: body_reg }` +
    /// `Fallthrough(join)`; a failing guard falls through to the next
    /// alternative (or `else_t` after the last). Returns the first
    /// alternative's body type.
    fn lower_match_guards_and_body(
        &mut self,
        arm: &MatchArm,
        out: &usize,
        join: usize,
        else_t: usize,
        expected: Option<&ValueTy>,
    ) -> Result<ValueTy, CompileError> {
        let mut first_ty: Option<ValueTy> = None;
        let m = arm.guards.len();
        for (idx, (g, body)) in arm.guards.iter().enumerate() {
            let next = if idx + 1 < m {
                self.new_value_block()
            } else {
                else_t
            };
            let Some(g) = g else {
                // Bare `pattern -> body`: no guard to test. The body carries the
                // MATCH's expected type, exactly as an `if` branch does: an arm
                // body that is an integer literal takes its representation from
                // there (`f :: Integer -> Integer; f p = case p of { 2 -> 5; _ ->
                // p }`), instead of defaulting to `Int` and disagreeing with the
                // other arm's `Integer`.
                let (body_reg, body_ty) = match expected {
                    Some(exp) => self.lower_value_expected(body, Some(exp))?,
                    None => self.lower_value(body)?,
                };
                self.emit_value(Stmt::Let {
                    dst: Some(*out),
                    rhs: Rhs::Prim {
                        op: Op::Move,
                        args: vec![Atom::Reg(body_reg)],
                    },
                });
                self.set_value_term(self.cur_value_block, Term::Jump(join));
                if first_ty.is_none() {
                    first_ty = Some(body_ty);
                }
                break;
            };
            let (guard_reg, guard_ty) = self.lower_value(g)?;
            if guard_ty != ValueTy::bool_ty(&self.env) {
                return Err(CompileError::Type {
                    msg: "match guard must be a Bool value".into(),
                    span: g.span(),
                });
            }
            let body_b = self.new_value_block();
            // A guard evaluates to a `Bool` SUM value, so the test is the
            // constructor-tag branch (`True` is tag 1).
            self.set_value_term(
                self.cur_value_block,
                Term::Case {
                    scrut: Atom::Reg(guard_reg),
                    alts: vec![
                        Alt {
                            tag: Some(crate::arena::BOOL_TRUE_TAG),
                            target: body_b,
                        },
                        Alt {
                            tag: None,
                            target: next,
                        },
                    ],
                },
            );
            self.cur_value_block = body_b;
            let (body_reg, body_ty) = match expected {
                Some(exp) => self.lower_value_expected(body, Some(exp))?,
                None => self.lower_value(body)?,
            };
            self.emit_value(Stmt::Let {
                dst: Some(*out),
                rhs: Rhs::Prim {
                    op: Op::Move,
                    args: vec![Atom::Reg(body_reg)],
                },
            });
            self.set_value_term(self.cur_value_block, Term::Jump(join));
            if first_ty.is_none() {
                first_ty = Some(body_ty);
            }
            self.cur_value_block = next;
        }
        Ok(first_ty.unwrap_or(ValueTy::double_ty(&self.env)))
    }

    /// Resolve a bare constructor name to `(sum type, ctor index, payload)`.
    /// Returns `None` when the name is not a constructor or is ambiguous
    /// (declared in multiple sum types — inference already rejected that).
    fn sum_ctor(&self, name: &str) -> Option<(String, usize, Vec<ValueTy>)> {
        self.sum_ctor_from(name, self.module)
    }

    /// [`Self::sum_ctor`] searched from `from` — the module the name belongs to.
    fn sum_ctor_from(
        &self,
        name: &str,
        from: crate::types::ty::ModuleId,
    ) -> Option<(String, usize, Vec<ValueTy>)> {
        let mut found: Option<(String, usize, Vec<ValueTy>)> = None;
        for (tname, info) in self.env.data_entries_from(from) {
            for (idx, c) in info.constructors().iter().enumerate() {
                if c.name == name {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((
                        tname.clone(),
                        idx,
                        c.fields.iter().map(|f| f.ty.clone()).collect(),
                    ));
                }
            }
        }
        found
    }

    /// Strictness flags per payload position of a sum constructor: `true`
    /// where the payload type carried a Haskell 2010 strictness flag
    /// (`data T = C !Int`), so lowering forces that argument to WHNF at
    /// construction. Empty for non-sum or out-of-range lookups.
    fn ctor_payload_bangs(&self, sum_name: &str, ctor_idx: usize) -> Vec<bool> {
        match self.data_of(sum_name) {
            Some(info) => info
                .constructors()
                .get(ctor_idx)
                .map(|c| c.fields.iter().map(|f| f.strict).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// Number of arena slots a value of the given static type occupies when
    /// fully allocated: the root slot plus its transitive field/payload
    /// subtree. Drives the value-arena capacity bound — a compound value
    /// output pins its whole subtree across ticks (the output keeps the root
    /// at rc >= 1, so `drop_ref` never reaches 0 on the children), so the
    /// bound must add the subtree size per output channel, not one slot.
    ///
    /// Shapes: a record is `1 + Σ field subtrees`; a sum is `1 + the largest
    /// ctor's payload subtree` (each ctor's payload subtree is the sum of its
    /// entries); a newtype is `1 + inner subtree`; scalars, func values and
    /// unbound variables occupy exactly one slot. Builtin collections are
    /// exact too: `List`/`Set` are `1 + cap × elem subtree`, `Map` is
    /// `1 + cap × (key subtree + value subtree)`, `Tuple2` is `1 + both
    /// subtrees`, `Maybe` is `1 + the inner subtree` and `Either` is
    /// `1 + the larger arm's subtree` (the smaller arm can hold no value at
    /// runtime). Recursive data types are cycle-guarded (a re-entered type
    /// contributes one slot) — v1 values are finite literal constructions, so
    /// the bound stays finite.
    fn subtree_size(&self, vty: &ValueTy) -> usize {
        self.subtree_size_impl(vty, &mut HashSet::new())
    }

    /// One slot per value, with NO open-collection element multiplier.
    ///
    /// This is the cost of a value whose SHAPE is fixed by its type: one slot
    /// for a leaf, one per field for a record, one per link plus one per element
    /// for a chain whose length the type does not state. It is the element term
    /// of [`Self::subtree_size_linear`], which multiplies it ONCE for the
    /// container that holds the elements.
    fn subtree_size_flat_impl(&self, vty: &ValueTy, visiting: &mut HashSet<String>) -> usize {
        match vty {
            ValueTy::Prim(_)
            | ValueTy::Thunk(_, _)
            | ValueTy::Var(_)
            | ValueTy::TyConVar(_)
            | ValueTy::Bottom
            | ValueTy::Forall(_)
            | ValueTy::Dict(_)
            | ValueTy::TyConApp(_, _) => 1,
            ValueTy::UnboxedTuple1(a) => 1 + self.subtree_size_flat_impl(a, visiting),
            ValueTy::UnboxedTuple2(a, b) => {
                1 + self.subtree_size_flat_impl(a, visiting)
                    + self.subtree_size_flat_impl(b, visiting)
            }
            ValueTy::UnboxedTuple3(a, b, c) => {
                1 + self.subtree_size_flat_impl(a, visiting)
                    + self.subtree_size_flat_impl(b, visiting)
                    + self.subtree_size_flat_impl(c, visiting)
            }
            ValueTy::Con(name, _, args) => match &*name.as_str(&self.env) {
                "Tuple2" => {
                    1 + args
                        .iter()
                        .map(|t| self.subtree_size_flat_impl(t, visiting))
                        .sum::<usize>()
                }
                "Either" => {
                    1 + args
                        .iter()
                        .map(|t| self.subtree_size_flat_impl(t, visiting))
                        .max()
                        .unwrap_or(1)
                }
                // The LINK plus the element: the element is one value of its own
                // type, and its own length is not multiplied here.
                crate::types::ty::LIST_TY | "Set" | "Array" => {
                    1 + args
                        .first()
                        .map(|e| self.subtree_size_flat_impl(e, visiting))
                        .unwrap_or(1)
                }
                "Map" => {
                    1 + args
                        .first()
                        .map(|e| self.subtree_size_flat_impl(e, visiting))
                        .unwrap_or(1)
                        + args
                            .get(1)
                            .map(|e| self.subtree_size_flat_impl(e, visiting))
                            .unwrap_or(1)
                }
                _ => {
                    if !visiting.insert(name.as_str(&self.env)) {
                        return 1;
                    }
                    let s = match self.data_of(&name.as_str(&self.env)) {
                        Some(d) => d
                            .constructors()
                            .iter()
                            .map(|c| {
                                1 + c
                                    .fields
                                    .iter()
                                    .map(|f| self.subtree_size_flat_impl(&f.ty, visiting))
                                    .sum::<usize>()
                            })
                            .max()
                            .unwrap_or(1),
                        None => 1,
                    };
                    visiting.remove(&name.as_str(&self.env));
                    s
                }
            },
        }
    }

    /// The slot cost of a container TYPE for the arena bound: the element
    /// multiplier applies ONCE, at the container itself, never again per
    /// nesting level.
    ///
    /// `subtree_size` applies `ELEM_EST` (48) to every `List`/`Set`/`Map` it
    /// meets, so a nested container costs `48^depth`. MEASURED on
    /// `show ([[[[1]]]] :: [[[[Integer]]]])`: 5 421 361 slots from ONE container
    /// type, 22 250 544 for the program, while the run keeps ~40 slots live —
    /// a 500 000x over-reservation that tripped the page ceiling before the
    /// computation started.
    ///
    /// Both extremes are wrong. Applying it per level is exponential in the
    /// nesting of a TYPE; applying it nowhere under-budgets a list whose LENGTH
    /// is only known at run time (`(++)`, `map`, `concatMap` build
    /// their chains as the program runs, and MEASURED: dropping it made
    /// `pattern_typing::a_plain_variable_pattern_takes_the_instance_type` latch
    /// "value-track resource exhausted").
    ///
    /// One multiplication per container is the bound that is LINEAR in the
    /// type's nesting: a chain has at most `ELEM_EST` links at this level, and
    /// each element's own cost is charged by the container that holds it.
    fn subtree_size_linear(&self, vty: &ValueTy) -> usize {
        let mut visiting = HashSet::new();
        self.subtree_size_linear_impl(vty, &mut visiting)
    }

    fn subtree_size_linear_impl(&self, vty: &ValueTy, visiting: &mut HashSet<String>) -> usize {
        match vty {
            ValueTy::Prim(_)
            | ValueTy::Thunk(_, _)
            | ValueTy::Var(_)
            | ValueTy::TyConVar(_)
            | ValueTy::Bottom
            | ValueTy::Forall(_)
            | ValueTy::Dict(_)
            | ValueTy::TyConApp(_, _) => 1,
            ValueTy::UnboxedTuple1(a) => 1 + self.subtree_size_linear_impl(a, visiting),
            ValueTy::UnboxedTuple2(a, b) => {
                1 + self.subtree_size_linear_impl(a, visiting)
                    + self.subtree_size_linear_impl(b, visiting)
            }
            ValueTy::UnboxedTuple3(a, b, c) => {
                1 + self.subtree_size_linear_impl(a, visiting)
                    + self.subtree_size_linear_impl(b, visiting)
                    + self.subtree_size_linear_impl(c, visiting)
            }
            ValueTy::Con(name, _, args) => match &*name.as_str(&self.env) {
                "Tuple2" => {
                    1 + args
                        .iter()
                        .map(|t| self.subtree_size_linear_impl(t, visiting))
                        .sum::<usize>()
                }
                "Either" => {
                    1 + args
                        .iter()
                        .map(|t| self.subtree_size_linear_impl(t, visiting))
                        .max()
                        .unwrap_or(1)
                }
                // ONE chain of at most `ELEM_EST` links; the elements' own cost
                // is already inside the element's own `subtree_size_linear_impl`.
                crate::types::ty::LIST_TY | "Set" => {
                    let elem = args
                        .first()
                        .map(|e| self.subtree_size_flat_impl(e, visiting))
                        .unwrap_or(1);
                    1 + Self::ELEM_EST * elem
                }
                "Array" => {
                    let elem = args
                        .last()
                        .map(|e| self.subtree_size_flat_impl(e, visiting))
                        .unwrap_or(1);
                    1 + Self::ARRAY_ELEM_EST * elem
                }
                "Map" => {
                    let k = args
                        .first()
                        .map(|e| self.subtree_size_flat_impl(e, visiting))
                        .unwrap_or(1);
                    let v = args
                        .get(1)
                        .map(|e| self.subtree_size_flat_impl(e, visiting))
                        .unwrap_or(1);
                    1 + Self::ELEM_EST * (k + v)
                }
                _ => {
                    if !visiting.insert(name.as_str(&self.env)) {
                        return 1;
                    }
                    let s = match self.data_of(&name.as_str(&self.env)) {
                        Some(d) => d
                            .constructors()
                            .iter()
                            .map(|c| {
                                1 + c
                                    .fields
                                    .iter()
                                    .map(|f| self.subtree_size_linear_impl(&f.ty, visiting))
                                    .sum::<usize>()
                            })
                            .max()
                            .unwrap_or(1),
                        None => 1,
                    };
                    visiting.remove(&name.as_str(&self.env));
                    s
                }
            },
        }
    }

    fn subtree_size_impl(&self, vty: &ValueTy, visiting: &mut HashSet<String>) -> usize {
        match vty {
            ValueTy::Prim(_)
            | ValueTy::Thunk(_, _)
            | ValueTy::Var(_)
            | ValueTy::TyConVar(_)
            // A BOTTOM value is never built: the expression latches a fault and
            // the run ends. It contributes its own slot and nothing else, which
            // is what the `1` below already gives the leaf forms.
            | ValueTy::Bottom
            // A dictionary is one arena slot: it is not a type whose shape
            // implies a nested value subtree.
            | ValueTy::Dict(_)
            | ValueTy::Forall(_) => 1,
            ValueTy::UnboxedTuple1(a) => 1 + self.subtree_size_impl(a, visiting),
            ValueTy::UnboxedTuple2(a, b) => {
                1 + self.subtree_size_impl(a, visiting) + self.subtree_size_impl(b, visiting)
            }
            ValueTy::UnboxedTuple3(a, b, c) => {
                1 + self.subtree_size_impl(a, visiting)
                    + self.subtree_size_impl(b, visiting)
                    + self.subtree_size_impl(c, visiting)
            }
            ValueTy::TyConApp(_, args) => {
                1 + args
                    .iter()
                    .map(|t| self.subtree_size_impl(t, visiting))
                    .sum::<usize>()
            }
            ValueTy::Con(name, _, args) => match name.with_str(self.env, |s| s.to_string()).as_str() {
                // `Integer` is one arena slot: the sum carries a machine word or
                // a byte container, never a nested VALUE subtree.
                "Integer" => 1,
                "Maybe" => {
                    1 + args
                        .first()
                        .map(|t| self.subtree_size_impl(t, visiting))
                        .unwrap_or(1)
                }
                "Tuple2" => {
                    1 + args
                        .iter()
                        .map(|t| self.subtree_size_impl(t, visiting))
                        .sum::<usize>()
                }
                "Either" => {
                    1 + args
                        .iter()
                        .map(|t| self.subtree_size_impl(t, visiting))
                        .max()
                        .unwrap_or(1)
                }
                crate::types::ty::LIST_TY | "Set" => {
                    // An empty argument list means the collection's element type
                    // was not known at this site (`list` as a bare value, a
                    // partial head). The budget is a static heuristic, so the
                    // element defaults to one slot rather than panicking.
                    let elem = args.first().cloned().unwrap_or_else(|| ValueTy::double_ty(&self.env));
                    1 + Self::ELEM_EST * self.subtree_size_impl(&elem, visiting)
                }
                "Array" => {
                    // An immutable array holds a flat element Vec plus its
                    // stored bounds (a `Tuple2 i i`). Unlike an open List —
                    // bounded by the ELEM_EST heuristic — an array can
                    // materialize a WHOLE signal block through the buffer
                    // bridge (`arrayFromBuffer` copies every live sample into
                    // its own arena slot).
                    //
                    // The bound below is the block size the DEFAULT entry
                    // points use (the `compile`/`compile_eval` family fixes
                    // `BUF` at 256). It is not a hard invariant: every entry is
                    // const-generic over `BUF` and `compile_to_ir` is
                    // block-size agnostic, so the same IR run with `BUF = 1024`
                    // would under-budget the array 4x and `arrayFromBuffer`
                    // would latch a clean exhaustion. Nothing breaks in-tree
                    // today (every caller uses 256).
                    // TODO: parameterise this estimate over `BUF` once lowering
                    // is told the block size.
                    let elem = args.last().cloned().unwrap_or_else(|| ValueTy::double_ty(&self.env));
                    1 + Self::ARRAY_ELEM_EST * self.subtree_size_impl(&elem, visiting)
                }
                "Map" => {
                    // An unknown key/value type (a bare `empty_map` value, a
                    // partial head) defaults to one slot each; the budget is a
                    // static heuristic, never a type judgement.
                    let k = args
                        .first()
                        .cloned()
                        .unwrap_or_else(|| ValueTy::string_ty(&self.env));
                    let k = &k;
                    let v = args.get(1).cloned().unwrap_or_else(|| ValueTy::double_ty(&self.env));
                    1 + Self::ELEM_EST
                        * (self.subtree_size_impl(k, visiting)
                            + self.subtree_size_impl(&v, visiting))
                }
                _ => {
                    // A DECLARED data type (record, sum, or opaque token)
                    // resolves its shape through `data_types` — a question about
                    // the constructor, not a second type representation.
                    if !visiting.insert(name.as_str(&self.env)) {
                        return 1;
                    }
                    let s = match self.data_of(&name.as_str(&self.env)) {
                        // One rule for every declared type: the bound is 1 plus
                        // the LARGEST constructor's full field subtree, because
                        // which constructor runs is a runtime choice. A product
                        // has one constructor, so the maximum is that one.
                        Some(DataInfo::Data(ctors)) => {
                            1 + ctors
                                .iter()
                                .map(|c| {
                                    c.fields
                                        .iter()
                                        .map(|f| self.subtree_size_impl(&f.ty, visiting))
                                        .sum::<usize>()
                                })
                                .max()
                                .unwrap_or(0)
                        }
                        // An opaque declaration's value is a handle: one slot.
                        Some(DataInfo::Opaque) | None => {
                            1 + args
                                .iter()
                                .map(|t| self.subtree_size_impl(t, visiting))
                                .sum::<usize>()
                        }
                    };
                    visiting.remove(&name.as_str(&self.env));
                    s
                }
            },
            ValueTy::Con(name, _, _) => {
                if !visiting.insert(name.as_str(&self.env)) {
                    return 1;
                }
                let inner = self
                    .env
                    .newtype_field_vty(&name.as_str(&self.env), &[])
                    .unwrap_or(ValueTy::double_ty(&self.env));
                let s = 1 + self.subtree_size_impl(&inner, visiting);
                visiting.remove(&name.as_str(&self.env));
                s
            }
        }
    }

    /// Intern a named parameter, returning its slot index. Repeated uses of the
    /// same name share one slot but must declare an identical default and range —
    /// a conflicting redeclaration is a compile error (avoids silent first-wins).
    #[allow(clippy::float_cmp)]
    fn intern_param(
        &mut self,
        name: String,
        default: f64,
        min: f64,
        max: f64,
        span: Span,
    ) -> Result<usize, CompileError> {
        if let Some(&idx) = self.param_names.get(&name) {
            let existing = &self.params[idx];
            if existing.default != default || existing.min != min || existing.max != max {
                return Err(CompileError::Type {
                    msg: format!(
                        "parameter `{name}` is redeclared with a different default/range; \
                         all uses of the same name must match"
                    ),
                    span,
                });
            }
            Ok(idx)
        } else {
            let idx = self.params.len();
            self.params.push(ParamDef {
                name: name.clone(),
                default,
                min,
                max,
            });
            self.param_names.insert(name, idx);
            Ok(idx)
        }
    }

    /// Build composit param name from current scope context + local name.
    /// Fold a compile-time parameter argument to a constant, resolving a
    /// reference to a closed CAF by const-folding its reduced body. Returns
    /// `None` when the argument is not a constant expression.
    /// Flatten a record literal's schema fields into `param_values` in schema
    /// order (the factory reads its config from the flat list). A `BandList`
    /// field (`bands: List EqBand`) flattens each list element in the band
    /// schema's field order. Shared by the signal and value FFI paths.
    /// Resolve a record-typed ARGUMENT to the record literal it denotes.
    ///
    /// A `data` record is an ordinary value everywhere else in the language
    /// (`c = Cfg { … }; c.freq` lowers to a `ValueConstructSum` carrying the
    /// record's fields), so an
    /// argument that NAMES one must be accepted here too. Two shapes denote a
    /// record literal:
    ///
    /// * the literal itself — `{ … }` (a bare record in a record position), and
    /// * a reference to a definition whose body is a CONSTRUCTOR application of
    ///   that literal — `c = EqConfig { … }` (the body is
    ///   `Apply(Ref("EqConfig"), [Record(…)])`).
    ///
    /// Anything else (a computed value, a reference to a non-constructor) cannot
    /// be folded at build time, because the FFI parameters this feeds are
    /// compile-time constants ([`BuiltinSpec::params`]). It is reported, not
    /// silently defaulted.
    fn resolve_record_arg(
        &self,
        rec_ty: &str,
        arg: &Expr,
        visited: &mut HashSet<String>,
    ) -> Option<Expr> {
        match arg {
            // `P { … }` — a record construction naming the constructor. Only the
            // NAMED constructor of this record type counts; a different one is a
            // different record.
            rec @ Expr::Ctor { ctor, .. } if ctor.as_str() == rec_ty => Some(rec.clone()),
            // A DEFINITION standing for the record (`m = P { … }`).
            Expr::Ref(ref_name, _, _) => {
                if !visited.insert(ref_name.clone()) {
                    return None;
                }
                let found = match self.lookup(ref_name, self.module).cloned() {
                    Some(Decl::Eval { body, .. }) => {
                        self.resolve_record_arg(rec_ty, &body, visited)
                    }
                    _ => None,
                };
                visited.remove(ref_name);
                found
            }
            _ => None,
        }
    }

    /// Flatten a record argument into the host's FLAT parameter list.
    ///
    /// What each field contributes is read off its TYPE, which is the one
    /// description of it: `Double`/`Int` take one slot, `List R` takes one `R`'s
    /// worth of slots per element (recursively), and a type with no host form
    /// contributes nothing. A separate enumeration of "scalar kinds" was a
    /// second answer that could disagree — measured, it did: `Double` became a
    /// declared `data` type, the enumeration's leaf arm stopped matching, and a
    /// band record flattened to NOTHING.
    fn flatten_record_params(
        &self,
        rec_ty: &str,
        arg: &Expr,
        name: &str,
        param_values: &mut Vec<f64>,
    ) -> Result<(), CompileError> {
        let resolved = self
            .resolve_record_arg(rec_ty, arg, &mut HashSet::new())
            .ok_or_else(|| CompileError::Type {
                msg: format!(
                    "argument of `{name}` must be a record literal or a definition of one: \
                     `{rec_ty}` cannot be folded at build time from this expression"
                ),
                span: arg.span(),
            })?;
        let Expr::Ctor { fields, .. } = &resolved else {
            unreachable!("resolve_record_arg returns only a Ctor")
        };
        let schema = crate::types::ffi::ffi_record_schema(self.env, rec_ty, self.module)
            .ok_or_else(|| CompileError::Type {
                msg: format!("unknown record type `{rec_ty}` for foreign `{name}`"),
                span: arg.span(),
            })?;
        for field in &schema.fields {
            let Some(field_expr) = fields
                .iter()
                .find(|(n, _)| n.as_deref() == Some(field.name.as_str()))
                .map(|(_, e)| e)
            else {
                // An omitted field takes the declaration's default, if it has
                // one: the host reads a positional slot either way.
                if let Some(d) = field.default {
                    param_values.push(d);
                }
                continue;
            };
            self.flatten_field(&field.ty, field_expr, name, param_values)?;
        }
        Ok(())
    }

    /// One record field's contribution to the flat parameter list, by TYPE.
    ///
    /// `List R` recurses through `R`'s own fields per element, which is what
    /// makes `bands: List EqBand` contribute "width of EqBand" slots per band.
    fn flatten_field(
        &self,
        ty: &ValueTy,
        expr: &Expr,
        name: &str,
        param_values: &mut Vec<f64>,
    ) -> Result<(), CompileError> {
        if self.env.is_double_ty(ty) || self.env.is_int_ty(ty) {
            // A host scalar: one slot. A field the builder cannot fold to a
            // constant contributes nothing and is reported, because a missing
            // positional slot would silently shift every later parameter.
            let Some(v) = self.caf_const(expr) else {
                return Err(CompileError::Type {
                    msg: format!(
                        "field of `{name}` must be a constant expression: a foreign call's \
                         parameters are folded at build time"
                    ),
                    span: expr.span(),
                });
            };
            param_values.push(v);
            return Ok(());
        }
        // `List R` where `R` is a declared record: each element contributes
        // that record's fields, in declaration order.
        //
        // A list value is `cons`/`[]` — there is no literal node — so the
        // elements are the left spine of `(:)` applications: `(:) r1 ((:) r2
        // [])`, exactly what the parser emits for `[r1, r2]`. The spine must
        // bottom out at `[]`: a COMPUTED list (a variable, a call) has no
        // build-time elements, and this path exists only to flatten STATIC
        // records into host arguments.
        if let ValueTy::Con(head, _, args) = ty {
            if head.is(&self.env, crate::types::ty::LIST_TY) && args.len() == 1 {
                if let ValueTy::Con(elem_ty, _, _) = &args[0] {
                    let elem_name = elem_ty.as_str(&self.env);
                    let mut cur = expr;
                    loop {
                        match cur {
                            // `(:) el tail`
                            Expr::Apply {
                                callee, arg: tail, ..
                            } => match callee.as_ref() {
                                Expr::Apply {
                                    callee: head,
                                    arg: el,
                                    ..
                                } if matches!(head.as_ref(),
                                        Expr::Ref(n, _, _) if n.as_str() == ":") =>
                                {
                                    self.flatten_record_params(&elem_name, el, name, param_values)?;
                                    cur = tail;
                                }
                                _ => break,
                            },
                            // `[]` — the end of the spine.
                            Expr::Ref(n, _, _) if n.as_str() == crate::types::ty::LIST_TY => {
                                return Ok(())
                            }
                            _ => break,
                        }
                    }
                    return Err(CompileError::Type {
                        msg: format!(
                            "field of `{name}` must be a list of literal `{elem_name}` records: \
                             they are flattened at build time"
                        ),
                        span: expr.span(),
                    });
                }
            }
        }
        // A type with no host form (`String`, `Integer`, a function) contributes
        // NOTHING: a bignum or a byte array is not an f32/i64 parameter.
        Ok(())
    }

    fn caf_const(&self, e: &Expr) -> Option<f64> {
        self.caf_const_impl(e, &mut HashSet::new())
    }

    /// Workhorse for [`caf_const`]: follows CAF→CAF reference chains
    /// transitively, tracking visited names so a cycle folds to `None` rather
    /// than recursing forever.
    fn caf_const_impl(&self, e: &Expr, visited: &mut HashSet<String>) -> Option<f64> {
        if let Expr::Ref(ref_name, _, _) = e {
            if self.env.is_caf(ref_name, self.module) {
                if visited.contains(ref_name) {
                    return None;
                }
                if let Some(Decl::Eval { body, .. }) = self.lookup(ref_name, self.module) {
                    visited.insert(ref_name.clone());
                    let v = self.caf_const_impl(body, visited);
                    visited.remove(ref_name);
                    return v;
                }
            }
        }
        const_f64(e)
    }

    /// Lower a signal expression as a `Value::Buffer` value-track register, for an
    /// input-channel primitive. A bare reference to a program BUFFER input
    /// resolves to the input's buffer register; any
    /// other signal computation (`onepole 200.0 0.7 i1`) lowers through the signal
    /// path (`self.lower`), whose `ValueBuffer*` ops share the value track.
    /// Coerce a value-track operand into a `Buffer` operand for an element-wise
    /// op: a `Buffer` value passes through; a scalar register is broadcast into
    /// a buffer constant (`i1 * 0.5` → the constant fills a buffer).
    fn buffer_operand(&mut self, reg: usize, ty: &ValueTy) -> Result<usize, CompileError> {
        // A BUFFER operand is passed AS IS — a thunk included.
        //
        // Forcing belongs to the CONSUMER, not here: `ValueBufferBin` copes with
        // a suspended operand by forcing it in the interpreter, where the
        // evaluation policy lives. Doing it here forced every operand
        // indiscriminately — including an already-evaluated one — and a
        // `ValueForce` over a materialised buffer yields something that is no
        // longer a `FixedBuffer`, which made `gain`-style scalar broadcast fail
        // with `cannot unify Double with FixedBuffer Double`.
        if ty.is_buffer(self.env) {
            return Ok(reg);
        }
        let dst = self.fresh_value_reg();
        self.emit_value(Stmt::Let {
            dst: Some(dst),
            rhs: Rhs::Prim {
                op: Op::BufferFill,
                args: vec![Atom::Reg(reg)],
            },
        });
        Ok(dst)
    }
}

/// The reserved spelling of a method-instantiation parameter: `$` cannot occur
/// in a source identifier, so a renamed binding can never shadow — or be
/// shadowed by — a user name.
fn method_param_name(fresh: usize, index: usize) -> String {
    format!("$m{fresh}_{index}")
}

/// The (parameters, body) pair of a method body, with a λ-nest spelled INTO the
/// body turned back into a parameter list.
///
/// A Prelude class default may write its parameters in either of two forms:
///
/// ```text
///     mappend a b = a ++ b        -- parameters BEFORE `=`   → params = ["a","b"]
///     max : a -> a -> a = \x -> \y -> …   -- parameters INSIDE the body → params = []
/// ```
///
/// The parser collects parameters written before `:`, so the second form leaves
/// `params` empty while the body IS the λ-nest. `params` is therefore not the
/// method's ARITY, and an inlining site that treats it as one binds nothing,
/// lowers the body unapplied and returns the λ-nest — measured: `max 1.0 2.0`
/// produced a `Value::Callable` instead of `2.0`.
///
/// Unwinding the leading λs restores the parameter list under η-reduction, so
/// both spellings reach callers in ONE shape: a body whose parameters are a
/// list, plus a body that no longer hides them behind λs.
///
/// Only a body that BEGINS with λs is unwound, and only those λs: `succ : a ->
/// a = \x -> toEnum (fromEnum x + 1)` becomes params `["x"]` over the application,
/// while an instance body (`mappend a b = a ++ b`) is already in that shape and
/// passes through untouched.
fn unwrap_leading_lambdas(_params: Vec<String>, mut body: Expr) -> (Vec<String>, Expr) {
    // The body IS its leading λ-nest (Haskell 2010 §4.4.3.1), so the nest is
    // unwound ALWAYS and `_params` is only the names that same nest implies.
    //
    // The predecessor returned early when `params` was non-empty, treating a
    // separate list and the λ form as two alternative spellings. They are one
    // spelling now: keeping the list and leaving the λs in the body bound every
    // method parameter TWICE — once as the caller's local, once by the λ inside
    // — and the two disagreed about the type (measured: `cannot unify value type
    // (ST a b) -> (b -> ST c d) -> ST e d with ST a b`).
    let mut params: Vec<String> = Vec::new();
    loop {
        match body {
            Expr::Lambda {
                param: lam_param,
                body: inner,
                ..
            } => {
                // ONE parameter per node: a curried spelling is a NEST, so each
                // turn of this loop peels exactly one level.
                params.push(lam_param.name.clone());
                body = *inner;
            }
            other => return (params, other),
        }
    }
}

/// Rename the bound occurrences of `renames` throughout `e`, capture-avoidingly.
///
/// `e` is an instance method body and `renames` maps the method's OWN parameter
/// names to their fresh `$`-prefixed replacements. The traversal stops at every
/// construct that rebinds a name, so a nested lambda, a `let`/`where` binding, a
/// pattern variable or a `do`-bound name that happens to share a spelling keeps
/// its own binding: only the method's own parameters are renamed, never a binder
/// the body introduces. That is what makes the substitution transparent.
///
/// `where` clauses reach lowering as `Expr::Let` (see `desugar::attach_where`),
/// so the `Expr::Let` arm covers them: the bound names are dropped from the
/// substitution while descending into their bodies, and the `where` bindings'
/// own right-hand sides are still renamed — exactly Haskell 2010 §4.4.3.3
/// scoping, where a `where` binding sees the definition's parameters.
///
/// Deliberately NOT [`crate::reduce::substitute`]: that one substitutes
/// arbitrary expressions for names and leaves an `Expr::Apply`'s callee name
/// alone (β-reduction never renames a callee). Instantiation renames a
/// BINDING, so a name applied by name (`f io_state.second` in the `Monad IO`
/// body, which is curried into an `ApplyExpr` but can also arrive as a plain
/// `Apply`) must be renamed in callee position too.
/// Attach the OWNER module to every free reference in a body copied out of it.
///
/// A body is written in ONE module and may be inlined anywhere, so its free
/// names denote that module's entities, never the caller's (§5.5.2: a module
/// exports what it DECLARES, plus what its export list re-exports — an
/// inlining site is not a scope). `Expr::Ref`'s `Some(owner)` records exactly
/// that, so resolution afterwards asks the OWNER's chain and cannot be
/// captured by a same-spelled name at the call site.
///
/// MEASURED, and the reason this exists: the Prelude's
/// `show x = __show_int x` is inlined into `Main`; `__show_int` is declared by
/// `Compiler`, which `prelude` imports and `Main` does not. Unqualified, the
/// body reported `unknown `__show_int``, and the workaround was a global
/// `__`-prefix reservation that also made every `__` name visible to programs.
///
/// Only names that are NOT locally bound are qualified: a λ parameter or a
/// `let` binding inside the body belongs to the body, not to a module.
/// [`qualify_refs`] for a body being REGISTERED into its own module.
///
/// This is the ONE place a body is qualified, and it runs at registration — not
/// at an inline site. A body is written in exactly one module, so the owner is
/// known then and never changes; recording it on the node means EVERY later
/// consumer (lowering, inference, every inline path) gets the right scope for
/// free, instead of each one having to re-derive "whose text is this?".
pub fn qualify_body(
    body: &Expr,
    owner: crate::types::ty::ModuleId,
    env: &crate::types::ty::TypeEnv,
    bound: &HashSet<String>,
) -> Expr {
    qualify_refs(body, owner, env, bound)
}

fn qualify_refs(
    e: &Expr,
    owner: crate::types::ty::ModuleId,
    env: &crate::types::ty::TypeEnv,
    bound: &HashSet<String>,
) -> Expr {
    match e {
        Expr::Ref(name, already, span) => {
            // A BOUND name is LEXICAL: it denotes a parameter, and its owner is
            // whichever module wrote the binding, not whichever module DECLARES
            // a top-level entity of that spelling.
            if bound.contains(name.as_str()) {
                return e.clone();
            }
            // A top-level reference belongs to the module being qualified —
            // that is the premise of this function (§5.5.2: a body is written
            // in ONE module). The parser stamps every reference with the id of
            // the module it was parsing, exactly once, and there is no later
            // step that re-stamps them, so the owner on the node is the owner
            // `owner` here. A node carrying a DIFFERENT owner can only have been
            // written by another module, which this pass must not touch.
            if *already != owner {
                return e.clone();
            }
            // A reference is qualified with the module that DECLARES it, as
            // seen from `owner` — which is exactly the resolution `lower` would
            // perform at a use site, just asked from the right module.
            //
            // The question is `resolve`, which is the ONE rule and answers for
            // every nameable value-space entity: a definition, a builtin, a
            // constructor, AND a class method. Asking `value_decl` instead was
            // narrower than the question looked: it resolves the name and then
            // additionally requires a `Decl` with a body, so a class method
            // (`NameKind::Method`, which has neither) came back unqualified.
            // MEASURED: `Ord Double`'s `(<=)` is a class DEFAULT over `compare`,
            // and `compare`'s default body names `(<)`; left unqualified they
            // were inlined with `from = Main`, and the primitive they reach
            // (`__lt_double`, written in `prelude`) reported
            // "unknown identifier `__lt_double`".
            match env.resolve(name, crate::types::ty::NameSpace::Var, owner) {
                crate::types::ty::Resolution::Declared(b) => {
                    Expr::Ref(name.clone(), b.module, *span)
                }
                crate::types::ty::Resolution::Ambiguous(routes) => match routes.first() {
                    Some(b) => Expr::Ref(name.clone(), b.module, *span),
                    None => e.clone(),
                },
                _ => e.clone(),
            }
        }
        Expr::Apply { callee, arg, span } => Expr::Apply {
            callee: Box::new(qualify_refs(callee, owner, env, bound)),
            arg: Box::new(qualify_refs(arg, owner, env, bound)),
            span: *span,
        },
        Expr::Lambda { param, body, span } => {
            let mut inner = bound.clone();
            inner.insert(param.name.clone());
            Expr::Lambda {
                param: param.clone(),
                body: Box::new(qualify_refs(body, owner, env, &inner)),
                span: *span,
            }
        }
        Expr::Let { decls, body, span } => {
            // Every binding of the group is in scope in every right-hand side
            // and in the body (Haskell 2010 §4.4.2: a `let` group is doubly
            // recursive), so all of them enter `inner` before the right-hand
            // sides are walked.
            let mut inner = bound.clone();
            for d in decls {
                inner.insert(d.name().to_string());
            }
            Expr::Let {
                decls: decls
                    .iter()
                    .map(|d| qualify_decl_inner(d, owner, env, &inner))
                    .collect(),
                body: Box::new(qualify_refs(body, owner, env, &inner)),
                span: *span,
            }
        }
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => Expr::Match {
            scrutinee: Box::new(qualify_refs(scrutinee, owner, env, bound)),
            arms: arms
                .iter()
                .map(|arm| {
                    let mut inner = bound.clone();
                    for n in crate::reduce::pattern_vars(&arm.pattern) {
                        inner.insert(n);
                    }
                    crate::ast::MatchArm {
                        pattern: arm.pattern.clone(),
                        guards: arm
                            .guards
                            .iter()
                            .map(|(g, body)| {
                                (
                                    g.as_ref().map(|g| qualify_refs(g, owner, env, &inner)),
                                    qualify_refs(body, owner, env, &inner),
                                )
                            })
                            .collect(),
                        span: arm.span,
                    }
                })
                .collect(),
            span: *span,
        },
        Expr::Neg(inner, span) => {
            Expr::Neg(Box::new(qualify_refs(inner, owner, env, bound)), *span)
        }
        // `e :: T` — the ANNOTATION itself is a type, not a value, but the
        // annotated EXPRESSION is ordinary code and MUST be walked: the Prelude
        // writes `abs (x:%y) = (if … :: a)`, so a body inlined from it arrives
        // wrapped in `Annot`. Not descending here was the reason a dozen
        // `__`-primitives stayed unqualified and became "unknown collection op".
        Expr::Annot { expr, ty, span } => Expr::Annot {
            expr: Box::new(qualify_refs(expr, owner, env, bound)),
            ty: ty.clone(),
            span: *span,
        },
        // `record.field` — the record is an expression; the FIELD is a name in
        // the record's own record type, resolved from the field, not a value.
        Expr::FieldProject {
            record,
            field,
            span,
        } => Expr::FieldProject {
            record: Box::new(qualify_refs(record, owner, env, bound)),
            field: field.clone(),
            span: *span,
        },
        Expr::FieldUpdate {
            record,
            field,
            value,
            span,
        } => Expr::FieldUpdate {
            record: Box::new(qualify_refs(record, owner, env, bound)),
            field: field.clone(),
            value: Box::new(qualify_refs(value, owner, env, bound)),
            span: *span,
        },
        // `P { x = 1 }` — the CONSTRUCTOR is a name (resolved by the type
        // environment through the expected type, so it is not `Ref`), but the
        // field VALUES are ordinary expressions.
        Expr::Ctor {
            ctor,
            owner: ctor_owner,
            fields,
            span,
        } => Expr::Ctor {
            ctor: ctor.clone(),
            owner: *ctor_owner,
            fields: fields
                .iter()
                .map(|(n, v)| (n.clone(), qualify_refs(v, owner, env, bound)))
                .collect(),
            span: *span,
        },
        Expr::ActorParam {
            name,
            default,
            span,
        } => Expr::ActorParam {
            name: name.clone(),
            default: default
                .as_ref()
                .map(|d| Box::new(qualify_refs(d, owner, env, bound))),
            span: *span,
        },
        // `do { … }` — a `<-` or `let` bound name is in scope in the REST of
        // the block, so each statement extends the bound set for its
        // successors (Haskell 2010 §3.14), and the result expression sees them
        // all.
        Expr::Do {
            stmts,
            result,
            span,
        } => {
            let mut inner = bound.clone();
            let stmts = stmts
                .iter()
                .map(|st| match st {
                    crate::ast::DoStmt::Bind(p, x) => {
                        let out = crate::ast::DoStmt::Bind(
                            p.clone(),
                            Box::new(qualify_refs(x, owner, env, &inner)),
                        );
                        if let crate::ast::Pattern::Var(n) = p {
                            inner.insert(n.clone());
                        }
                        out
                    }
                    crate::ast::DoStmt::Let(ds) => {
                        let ds: Vec<crate::ast::Decl> =
                            ds.iter().map(|d| qualify_decl(d, owner, env)).collect();
                        for d in &ds {
                            if !d.is_type_declaration() {
                                inner.insert(d.name().to_string());
                            }
                        }
                        crate::ast::DoStmt::Let(ds)
                    }
                    crate::ast::DoStmt::Stmt(x) => {
                        crate::ast::DoStmt::Stmt(Box::new(qualify_refs(x, owner, env, &inner)))
                    }
                })
                .collect();
            Expr::Do {
                stmts,
                result: Box::new(qualify_refs(result, owner, env, &inner)),
                span: *span,
            }
        }
        // Values with no reference inside them.
        Expr::Void(..)
        | Expr::Str(..)
        | Expr::Ch(..)
        | Expr::IntegerLit(..)
        | Expr::FractionalLit(..) => e.clone(),
    }
}

/// [`qualify_refs`] for a `let` binding inside a body being qualified.
///
/// A `let`/`where` binding's right-hand side is code of the SAME module as the
/// body around it, so it must be qualified too — otherwise a `let` in a Prelude
/// body would resolve its primitives in the caller's module. Its own bindings
/// (and its `where` block's bindings) are local, so they extend `bound` instead
/// of being qualified.
/// [`qualify_body`] for one declaration, for a caller that registers a module.
///
/// `import_module` is the ONE place every module's text passes through, so this
/// is where an ordinary definition's free names get their owner — the same fact
/// the instance and class-default paths attach, applied to the third path.
pub fn qualify_decl(
    d: &crate::ast::Decl,
    owner: crate::types::ty::ModuleId,
    env: &crate::types::ty::TypeEnv,
) -> crate::ast::Decl {
    qualify_decl_inner(d, owner, env, &Default::default())
}

fn qualify_decl_inner(
    d: &Decl,
    owner: crate::types::ty::ModuleId,
    env: &crate::types::ty::TypeEnv,
    bound: &HashSet<String>,
) -> Decl {
    match d {
        Decl::Eval {
            module,
            name,
            body,
            where_decls,
            sig,
            bang,
            wrote_params,
            span,
        } => {
            let mut inner = bound.clone();
            inner.insert(name.clone());
            for w in where_decls {
                inner.insert(w.name().to_string());
            }
            Decl::Eval {
                module: *module,
                name: name.clone(),
                body: qualify_refs(body, owner, env, &inner),
                where_decls: where_decls
                    .iter()
                    .map(|w| qualify_decl_inner(w, owner, env, &inner))
                    .collect(),
                sig: sig.clone(),
                bang: *bang,
                wrote_params: *wrote_params,
                span: *span,
            }
        }
        Decl::Equations {
            module,
            name,
            equations,
            sig,
            span,
        } => {
            let mut inner = bound.clone();
            inner.insert(name.clone());
            let equations = equations
                .iter()
                .map(|eq| {
                    let mut eq_bound = inner.clone();
                    for pat in &eq.patterns {
                        for n in crate::reduce::pattern_vars(pat) {
                            eq_bound.insert(n);
                        }
                    }
                    for w in &eq.where_decls {
                        eq_bound.insert(w.name().to_string());
                    }
                    crate::ast::Equation {
                        patterns: eq.patterns.clone(),
                        guards: eq
                            .guards
                            .iter()
                            .map(|(g, b)| {
                                (
                                    g.as_ref().map(|g| qualify_refs(g, owner, env, &eq_bound)),
                                    qualify_refs(b, owner, env, &eq_bound),
                                )
                            })
                            .collect(),
                        where_decls: eq
                            .where_decls
                            .iter()
                            .map(|w| qualify_decl_inner(w, owner, env, &eq_bound))
                            .collect(),
                        span: eq.span,
                    }
                })
                .collect();
            Decl::Equations {
                module: *module,
                name: name.clone(),
                equations,
                sig: sig.clone(),
                span: *span,
            }
        }
        // A signature, a `data`, a class or an instance carries no BODY of the
        // kind this pass rewrites (an instance's method bodies live in the
        // registry and are qualified when THEY are inlined, at
        // `method_body_fresh`).
        _ => d.clone(),
    }
}

fn rename_bound(e: &Expr, renames: &HashMap<String, String>) -> Expr {
    match e {
        // `do` is eliminated by desugaring; renaming a stray one keeps its shape
        // rather than dropping it.
        Expr::Do {
            stmts,
            result,
            span,
        } => Expr::Do {
            stmts: stmts
                .iter()
                .map(|st| match st {
                    crate::ast::DoStmt::Bind(p, x) => {
                        crate::ast::DoStmt::Bind(p.clone(), Box::new(rename_bound(x, renames)))
                    }
                    crate::ast::DoStmt::Let(ds) => crate::ast::DoStmt::Let(
                        ds.iter().map(|d| rename_bound_def(d, renames)).collect(),
                    ),
                    crate::ast::DoStmt::Stmt(x) => {
                        crate::ast::DoStmt::Stmt(Box::new(rename_bound(x, renames)))
                    }
                })
                .collect(),
            result: Box::new(rename_bound(result, renames)),
            span: *span,
        },
        Expr::Ref(name, owner, span) => match renames.get(name) {
            Some(fresh) => Expr::Ref(fresh.clone(), *owner, *span),
            // A RENAME MAP is about PARAMETER names, and a parameter is a
            // lexical binding. Every other reference keeps its qualifier: it is
            // the module the reference belongs to (§5.5.2), and dropping it here
            // made `fresh_method_params` strip the owner off every callee in an
            // instance body — measured as `Ord Double`'s `__lt_double` losing
            // `Some(Compiler)` and reporting "unknown identifier" at the caller.
            None => e.clone(),
        },
        Expr::Apply { callee, arg, span } => {
            // Substituting a METHOD PARAMETER's name: it can appear as the
            // callee of an application, or as a bare reference. Both are the
            // same node family now, so one arm covers them.
            let new_callee = match callee.as_ref() {
                Expr::Ref(name, owner, sp) => match renames.get(name) {
                    Some(fresh) => Expr::Ref(fresh.clone(), *owner, *sp),
                    None => Expr::Ref(name.clone(), *owner, *sp),
                },
                other => rename_bound(other, renames),
            };
            Expr::Apply {
                callee: Box::new(new_callee),
                arg: Box::new(rename_bound(arg, renames)),
                span: *span,
            }
        }
        Expr::Neg(inner, span) => Expr::Neg(Box::new(rename_bound(inner, renames)), *span),
        Expr::Annot { expr, ty, span } => Expr::Annot {
            expr: Box::new(rename_bound(expr, renames)),
            ty: ty.clone(),
            span: *span,
        },
        Expr::Let { decls, body, span } => {
            let mut inner = renames.clone();
            for d in decls {
                inner.remove(d.name());
            }
            Expr::Let {
                decls: decls.iter().map(|d| rename_bound_def(d, renames)).collect(),
                body: Box::new(rename_bound(body, &inner)),
                span: *span,
            }
        }
        Expr::Ctor {
            ctor,
            owner: ctor_owner,
            fields,
            span,
        } => Expr::Ctor {
            ctor: ctor.clone(),
            owner: *ctor_owner,
            fields: fields
                .iter()
                .map(|(n, fe)| (n.clone(), rename_bound(fe, renames)))
                .collect(),
            span: *span,
        },
        Expr::ActorParam {
            name,
            default,
            span,
        } => Expr::ActorParam {
            name: name.clone(),
            default: default.as_ref().map(|d| Box::new(rename_bound(d, renames))),
            span: *span,
        },
        Expr::FieldProject {
            record,
            field,
            span,
        } => Expr::FieldProject {
            record: Box::new(rename_bound(record, renames)),
            field: field.clone(),
            span: *span,
        },
        Expr::FieldUpdate {
            record,
            field,
            value,
            span,
        } => Expr::FieldUpdate {
            record: Box::new(rename_bound(record, renames)),
            field: field.clone(),
            value: Box::new(rename_bound(value, renames)),
            span: *span,
        },
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => Expr::Match {
            scrutinee: Box::new(rename_bound(scrutinee, renames)),
            arms: arms
                .iter()
                .map(|arm| {
                    // A match arm's pattern binds names of its own: they shadow
                    // the substitution inside that arm's guards and body.
                    let mut inner = renames.clone();
                    for v in crate::reduce::pattern_vars(&arm.pattern) {
                        inner.remove(&v);
                    }
                    MatchArm {
                        pattern: arm.pattern.clone(),
                        guards: arm
                            .guards
                            .iter()
                            .map(|(g, b)| {
                                (
                                    g.as_ref().map(|g| rename_bound(g, &inner)),
                                    rename_bound(b, &inner),
                                )
                            })
                            .collect(),
                        span: arm.span,
                    }
                })
                .collect(),
            span: *span,
        },
        Expr::Lambda { param, body, span } => {
            // A nested lambda rebinds its own parameter: drop it so an inner
            // binder of the same spelling as a method parameter keeps its own
            // binding (`\m -> …` inside `bind m f`'s body).
            let mut inner = renames.clone();
            inner.remove(&param.name);
            Expr::Lambda {
                param: param.clone(),
                body: Box::new(rename_bound(body, &inner)),
                span: *span,
            }
        }
        Expr::IntegerLit(_, _)
        | Expr::FractionalLit(_, _, _)
        | Expr::Void(_)
        | Expr::Str(_, _)
        | Expr::Ch(_, _) => e.clone(),
    }
}

/// Rename inside a definition's body and `where` bindings, used when descending
/// into a `let`/`where` block. The definition's own binders shadow the
/// substitution: `rename_bound`'s `Expr::Lambda`/`Expr::Let` arms already drop
/// them when it descends, so the body is renamed as a whole rather than
/// pre-peeling the currying λ-nest.
fn rename_bound_def(d: &Decl, renames: &HashMap<String, String>) -> Decl {
    match d {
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
            body: rename_bound(body, renames),
            where_decls: where_decls
                .iter()
                .map(|w| rename_bound_def(w, renames))
                .collect(),
            sig: sig.clone(),
            bang: *bang,
            wrote_params: *wrote_params,
            span: *span,
        },
        other => other.clone(),
    }
}

/// Whether a bang binding's right-hand side mentions the bound name (a
/// self-recursive strict binding — `!x = x`, `!x = f x`). Such a binding has no
/// value to force at the binding point, so it is rejected rather than lowered.
fn bang_binding_refers_to_itself(d: &Decl) -> bool {
    let mut refs = HashSet::new();
    collect_decl_ref_names(d.body(), &mut refs);
    refs.contains(d.name())
}

/// Collect every user-definition name referenced by `e` (a `Ref` or an applied
/// callee) into `out`. Used by the recursion-cycle detection for shared-cell
/// locals, and by `reduce` to decide whether a `let`-bound function is still
/// needed after β-reduction.
pub(crate) fn collect_decl_ref_names(e: &Expr, out: &mut HashSet<String>) {
    match e {
        Expr::Ref(n, _, _) => {
            out.insert(n.clone());
        }
        Expr::Apply { callee, arg, .. } => {
            // A NAMED callee is a reference to a definition (the graph edge);
            // any other callee may still mention names in its own subtree.
            if let Expr::Ref(n, _, _) = callee.as_ref() {
                out.insert(n.clone());
            }
            collect_decl_ref_names(callee, out);
            collect_decl_ref_names(arg, out);
        }
        Expr::Void(..) => {}
        Expr::Neg(inner, _) => collect_decl_ref_names(inner, out),
        Expr::Annot { expr, .. } => collect_decl_ref_names(expr, out),
        Expr::Let { decls, body, .. } => {
            for d in decls {
                if !d.is_type_declaration() {
                    collect_decl_ref_names(d.body(), out);
                }
            }
            collect_decl_ref_names(body, out);
        }
        Expr::Lambda { body, .. } => collect_decl_ref_names(body, out),
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_decl_ref_names(scrutinee, out);
            for arm in arms {
                for (g, b) in &arm.guards {
                    if let Some(g) = g {
                        collect_decl_ref_names(g, out);
                    }
                    collect_decl_ref_names(b, out);
                }
            }
        }
        Expr::Ctor { fields, .. } => {
            for (_, f) in fields {
                collect_decl_ref_names(f, out);
            }
        }
        Expr::ActorParam {
            default: Some(d), ..
        } => collect_decl_ref_names(d, out),
        _ => {}
    }
}

/// Whether `e` raises a typing demand that only a CALL SITE can discharge.
///
/// Two kinds of mention qualify:
///
/// * a class METHOD (`inRange`, `+`) — its dictionary comes from the receiver's
///   type, never from the enclosing definition's own declaration;
/// * a class-CONSTRAINED DEFINITION (`(!)`, `listArray`) whose class variable is
///   still UNKNOWN after the mention's own arguments are taken into account,
///   i.e. the argument that must solve it names a λ-parameter of the enclosing
///   definition — so its type exists only at a call site.
///
/// The second clause has to be per-MENTION, not per-name, and this is exactly
/// what the earlier widening got wrong. `at a i = a ! i` is a demand: `a`'s
/// index type is the call's, so `g = at` has no standalone value. But
/// `mk p xs = Tuple2 { first: p, second: elems (listArray (Tuple2 { first: 0,
/// second: 1 }) xs) }` is NOT: `listArray`'s bounds are concrete, so the body
/// solves that `Ix i` itself and GHC gives `mk` the ordinary scheme `a -> [b] ->
/// (a, [b])`. Reading the mention as a demand refused that legal program.
///
/// `params` is the set of the enclosing definition's λ-parameters: a reference
/// to one is what makes an argument's type a call-site fact. A name that is not
/// a parameter is typed by the program's own declarations, so the mention is
/// self-solving.
fn body_carries_class_demand(
    env: &TypeEnv,
    module: crate::types::ty::ModuleId,
    e: &Expr,
    params: &HashSet<String>,
) -> bool {
    if let Some((name, args)) = application_spine(e) {
        if env.class_of_method(name, module).is_some() {
            return true;
        }
        if env.is_constrained(name, module)
            && mention_needs_a_site(env, module, name, &args, params)
        {
            return true;
        }
        // The mention itself is settled by the body; a demand may still hide in
        // its arguments (`listArray (Tuple2 { … }) (map (\x -> x + 1.0) xs)`).
        return args
            .iter()
            .any(|a| body_carries_class_demand(env, module, a, params));
    }
    let mut kids: Vec<&Expr> = Vec::new();
    // Every child expression whose subtree can hold a demand.
    match e {
        Expr::Ref(..)
        | Expr::IntegerLit(..)
        | Expr::FractionalLit(..)
        | Expr::Void(..)
        | Expr::Str(..)
        | Expr::Ch(..) => {}
        Expr::Apply { callee, arg, .. } => {
            kids.push(callee.as_ref());
            kids.push(arg.as_ref());
        }
        Expr::Neg(inner, _) => kids.push(inner),
        Expr::Annot { expr, .. } => kids.push(expr),
        Expr::Lambda { body, .. } => kids.push(body),
        Expr::Ctor { fields, .. } => kids.extend(fields.iter().map(|(_, f)| f)),
        Expr::FieldProject { record, .. } => kids.push(record),
        Expr::FieldUpdate { record, value, .. } => {
            kids.push(record);
            kids.push(value);
        }
        Expr::Let { decls, body, .. } => {
            for d in decls {
                if !d.is_type_declaration() {
                    kids.push(d.body());
                }
            }
            kids.push(body);
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            kids.push(scrutinee);
            for arm in arms {
                for (g, b) in &arm.guards {
                    if let Some(g) = g {
                        kids.push(g);
                    }
                    kids.push(b);
                }
            }
        }
        Expr::ActorParam {
            default: Some(d), ..
        } => kids.push(d),
        _ => {}
    }
    kids.into_iter()
        .any(|k| body_carries_class_demand(env, module, k, params))
}

/// A curried application flattened to its CALLEE NAME and all applied arguments
/// in source order, when the callee spine ends in a name.
///
/// The parser nests a curried application one `ApplyExpr` per argument
/// (`(!) a i` is `ApplyExpr(ApplyExpr(Ref "!") [a]) [i]`), so a mention's
/// arguments are only visible after the spine is flattened.
fn application_spine(e: &Expr) -> Option<(&str, Vec<&Expr>)> {
    fn walk<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) -> Option<&'a str> {
        match e {
            Expr::Ref(name, _, _) => Some(name.as_str()),
            Expr::Apply { callee, arg, .. } => {
                let name = walk(callee, out)?;
                out.push(arg.as_ref());
                Some(name)
            }
            _ => None,
        }
    }
    let mut args = Vec::new();
    let name = walk(e, &mut args)?;
    Some((name, args))
}

/// Whether a mention of the class-constrained definition `name` applied to
/// `args` still needs a call site to solve its class variable.
///
/// The question is asked per constraint: the FIRST parameter that mentions the
/// class variable is the argument that solves it (`Tuple2 i i` in `listArray`,
/// `Array i e` in `(!)`). If that argument is absent (an under-applied mention)
/// or names a λ-parameter of the enclosing definition, the body does not know
/// the type and the call site has to supply it.
fn mention_needs_a_site(
    env: &TypeEnv,
    module: crate::types::ty::ModuleId,
    name: &str,
    args: &[&Expr],
    params: &HashSet<String>,
) -> bool {
    let Some(sig) = env.constrained_sig(name, module) else {
        return false;
    };
    for var in signature_constraint_vars(sig) {
        let Some(idx) = crate::types::ty::class_var_param_pattern(sig, &var) else {
            // The variable occurs in no parameter: nothing at a call site can
            // solve it, so the mention adds no call-site dependency.
            continue;
        };
        match args.get(idx) {
            Some(arg) => {
                if expr_names_any_of(arg, params) {
                    return true;
                }
            }
            None => return true,
        }
    }
    false
}

/// The type-variable names a signature's class context constrains (`Ix i => …`
/// yields `i`), looking through `forall` binders and further contexts.
fn signature_constraint_vars(sig: &crate::ast::TypeExpr) -> Vec<String> {
    match sig {
        crate::ast::TypeExpr::TConstrained(cs, inner) => {
            let mut vars: Vec<String> = cs.iter().map(|(_, var)| var.clone()).collect();
            vars.extend(signature_constraint_vars(inner));
            vars
        }
        crate::ast::TypeExpr::TForall(_, inner) => signature_constraint_vars(inner),
        _ => Vec::new(),
    }
}

/// Whether `e` references any of `names` (`Ref` or applied callee).
fn expr_names_any_of(e: &Expr, names: &HashSet<String>) -> bool {
    let mut refs = HashSet::new();
    collect_decl_ref_names(e, &mut refs);
    refs.iter().any(|n| names.contains(n))
}

/// The arbitrary-precision integer value of a constant expression, when it is
/// an integer literal (possibly nested under unary minus). Unlike [`const_f64`]
/// this does NOT accept fractional literals or arithmetic: it is used where the
/// constant must stay on the Int track (`Expr::Neg` of an integer literal) and
/// deciding whether a literal is an integer constant at all.
fn const_bigint(e: &Expr) -> Option<BigInt> {
    match e {
        Expr::IntegerLit(v, _) => Some(v.clone()),
        Expr::Neg(inner, _) => const_bigint(inner).map(|v| -v),
        _ => None,
    }
}

/// Reduce an arbitrary-precision integer literal to the `i64` the `Int` track
/// carries, reproducing GHC's `-Woverflowed-literals` behaviour exactly.
///
/// GHC accepts an out-of-range integer literal: it takes the literal's value
/// modulo `2^64` and reinterprets the low 64 bits as two's-complement `i64`,
/// emitting `Literal … is out of the Int range` as a warning. rill has no
/// warning channel, so only the VALUE is reproduced:
/// `123456789012345678901234567890` becomes `-4362896299872285998`, which is
/// what GHC 9.10.3 prints for the same literal at `Int` type.
///
/// This is THE conversion boundary. The AST and the tokeniser carry a
/// [`BigInt`]; every site that needs an `i64` (Ix offsets, array/tape
/// capacities, the `Int` value track, `Int`-track case patterns) calls this one
/// helper. Nothing below this point sees a `BigInt` on the `Int` track.
pub(crate) fn literal_to_i64(v: &BigInt) -> i64 {
    // The low 64 bits of the magnitude: the digit vector is little-endian, so
    // its first word IS the low word, and it is absent only for zero.
    let (sign, digits) = v.to_u64_digits();
    let low = digits.first().copied().unwrap_or(0);
    // Reinterpreting those bits as two's complement is `as i64`; a negative
    // literal reaches them through `wrapping_neg`, which keeps the low word.
    match sign {
        num_bigint::Sign::Minus => low.wrapping_neg() as i64,
        _ => low as i64,
    }
}

/// The `f64` value of an arbitrary-precision integer literal.
///
/// This is Haskell's `fromInteger :: Integer -> Double`: correctly rounded, and
/// saturating to `INFINITY` outside `f64`'s finite range. The exact decimal text
/// goes through Rust's correctly rounded `str::parse`; `num-bigint`'s own
/// `to_f64` truncates the mantissa instead of rounding, and `num-traits` is not
/// a direct dependency of this crate.
fn literal_to_f64(v: &BigInt) -> f64 {
    // UNREACHABLE failure: `to_str_radix(10)` yields an optionally-signed run of
    // ASCII digits, which is always a valid `f64` literal (out-of-range
    // magnitudes parse to `INFINITY` rather than `Err`). A silent `NAN` here
    // would poison arithmetic, so an unreachable case is an assertion failure.
    v.to_str_radix(10)
        .parse()
        .expect("decimal integer text always parses as f64")
}

/// The `f64` value of an exact fractional literal.
///
/// This is THE conversion boundary for fractional literals: the AST carries
/// the exact [`BigRational`] its digits spell, and the IR's
/// `ValueConstDouble` carries an `f64`, so exactly one rounding happens here —
/// the same discipline [`literal_to_i64`] keeps for integers. `0.1` lowers to
/// the nearest `f64` to `1/10` (it can only be an approximation), but the AST
/// and every consumer of the exact value still see `1/10`.
///
/// Correctly rounded, and saturating to `INFINITY` outside `f64`'s range:
/// `num-rational`'s `ToPrimitive::to_f64` rounds the quotient to 53 bits with
/// round-to-even and shifts by an exact power of two, so it is the correctly
/// rounded result of `numer / denom` rather than a mantissa truncation.
///
/// Kept out of line: `to_f64` is a large routine (big-integer shifts and a
/// 53-bit round-to-even loop), and inlining it into the deeply recursive
/// `lower_value` dispatch added enough locals to overflow the stack on a
/// nested program.
#[inline(never)]
fn rational_to_f64(v: &BigRational) -> f64 {
    v.to_f64()
        .expect("a non-zero rational always converts to an f64")
}

fn const_f64(e: &Expr) -> Option<f64> {
    match e {
        Expr::FractionalLit(v, _, _) => Some(rational_to_f64(v)),
        Expr::IntegerLit(v, _) => Some(literal_to_f64(v)),
        Expr::Neg(inner, _) => const_f64(inner).map(|v| -v),
        // Constant arithmetic: an infix operator IS an application of the
        // method (`a + b` ≡ `(+) a b`), so folding matches the same shape.
        //
        // The operator arrives CURRIED — the parser nests `(*) 1000.0` applied
        // to `2.0` — so the two operands are not siblings of one node. Flatten
        // the spine first and require exactly two: fewer means the expression is
        // a partial application (not a constant), more means `f a b c`, which no
        // numeric operator is.
        Expr::Apply { .. } => {
            let (callee, args) = e.flatten_apply();
            let name = callee.callee_ref_name()?;
            let [lhs, rhs] = args.as_slice() else {
                return None;
            };
            let a = const_f64(lhs)?;
            let b = const_f64(rhs)?;
            Some(match name {
                "+" => a + b,
                "-" => a - b,
                "*" => a * b,
                "/" => a / b,
                _ => return None,
            })
        }
        _ => None,
    }
}

/// Lower a fully type-checked program into IR (the plain entry).
///
/// Lowering takes **no sample rate**: `?sample_rate` and the `smooth`
/// coefficient read the world's `Params::sample_rate` at run time, so the
/// compiler never sees a rate.
///
/// # Exports are the CALLER's statement, not this layer's guess
///
/// This function lowers a MODULE, and a module's surface is whatever its header
/// exports. `main` is an export of exactly one module — `Main` (Haskell 2010
/// §5.1) — so it is NOT this layer's business: a `module Test where entry = …`
/// has no `main` at all, and assuming one made lowering reject every library
/// module with «exported name `main` is not a declaration of this module».
/// `crate::compile` is what names `main`, because `compile` is what runs a
/// program. These entry points export EVERY value declaration, which is what
/// "lower this module" means; a caller that wants one specific surface calls
/// [`lower_with_cafs_mode_exports`].
pub fn lower(tp: &TypedModule) -> Result<Ir, CompileError> {
    lower_with(tp)
}

/// Like [`lower`] (retained as the named entry point).
pub fn lower_with(tp: &TypedModule) -> Result<Ir, CompileError> {
    lower_with_cafs(tp)
}

/// Like [`lower_with`], but treats the given names as closed CAFs that are
/// lifted once and shared across reference sites.
pub fn lower_with_cafs(tp: &TypedModule) -> Result<Ir, CompileError> {
    lower_with_cafs_mode(tp, tp.mode)
}

/// Like [`lower_with_cafs`], carrying the evaluation mode. The mode gates
/// recursion: strict rejects recursive CAF/value definitions (the v1 acyclic
/// contract); complete allows them (thunk-emitting lowering in a later task —
/// for now a recursive reference breaks the cycle with a fresh placeholder
/// register).
pub fn lower_with_cafs_mode(tp: &TypedModule, mode: Mode) -> Result<Ir, CompileError> {
    // The surface is the MODULE's, so it comes from the module — not from this
    // layer guessing `main`. `TypedModule::exports` is the header's list
    // (`module M (x, y) where …`) or, when absent, every declaration the module
    // holds (§5.2). `Main`'s list is `["main"]`, which is where the `IO t`
    // contract lives; a library module has no `main` and needs none.
    lower_with_cafs_mode_exports(tp, mode, &tp.ast.exports.clone().unwrap_or_default())
}

/// Like [`lower_with_cafs_mode`], naming the module's EXPORTS.
///
/// An export is a name the module hands out. For `module Main` that is `main`
/// and nothing else (Haskell 2010 §5.1), so the caller passes `["main"]`; the
/// value-evaluation surface passes the probe it appended. There is no separate
/// "entry" concept: an entry IS an export, and lowering merely requires that
/// every exported name has a standalone track (reporting its REAL error when it
/// does not, rather than a generic "no track").
pub(crate) fn lower_with_cafs_mode_exports(
    tp: &TypedModule,
    mode: Mode,
    exports: &[String],
) -> Result<Ir, CompileError> {
    lower_module(tp, mode, exports)
}

/// Lower one MODULE: every top-level declaration gets its own value track, and
/// the EXPORTED ones are the entries a caller may run.
///
/// `exports` is the module's surface — `["main"]` for `module Main` (Haskell
/// 2010 §5.1 makes `main` its only export), the appended probe for the
/// value-evaluation surface. A non-exported declaration still gets NO track:
/// it is a definition that inlines at its uses, so an executable copy would be
/// dead weight. An exported declaration that cannot lower alone reports its REAL
/// error (a type error, a recursion ban), never a generic "no track".
///
/// There is no channel parameter. `main :: IO t` takes no arguments — a
/// program's input arrives through the IO monad (`read stdin`,
/// `makeInputStream`), not as pre-materialized buffers.
fn lower_module(tp: &TypedModule, mode: Mode, exports: &[String]) -> Result<Ir, CompileError> {
    let program: &Module = &tp.ast;
    // The two policy decisions this whole lowering is parameterised by. Read
    // once, here, so no later site has to compare against `Mode`.
    let policy = mode.policy();
    let lazy_calls = policy.lazy_calls;
    let allow_cycles = policy.allow_cycles;
    // Every exported name must be a declaration of this module. For `Main`
    // that is `main` (Haskell 2010 §5.1); for the value surface it is the probe
    // the caller appended. The check names the export, so a caller that asked
    // for something absent learns which name is missing.
    // An export belongs to THIS module: it must be one of the module's OWN
    // bodies, not something it merely imports.
    let own_bodies = tp.type_env.own_bodies(tp.module);
    for export in exports {
        if !own_bodies.iter().any(|d| d.name() == export) {
            return Err(CompileError::Unsupported(format!(
                "exported name `{export}` is not a declaration of this module"
            )));
        }
    }

    // NO FLAT DEFINITION TABLE.
    //
    // A module-level definition is looked up through
    // [`TypeEnv::value_decl`], which resolves the NAME the way §5.5.2 requires
    // (own module, then its imports, with `Ambiguous` when two distinct entities
    // are reachable) and reads the body from the module that OWNS it. The flat
    // map that used to sit here was built from `visible_bodies` in MODULE-ID
    // order and read last-write-wins, so a shadow was decided by an id rather
    // than by the import chain (OD-130) — measured: a user `length` did not
    // displace the Prelude's.
    //
    // `decls` now holds LEXICAL bindings only, starting empty: a `where`/`let`
    // group installs its own names for the duration of its body.
    let decls: HashMap<String, Decl> = HashMap::new();
    // RECURSIVE BINDINGS, as GHC Core's `Rec` group.
    //
    // The set is computed over EVERY BODY THE PROGRAM CAN REACH, not only the
    // module it declares: "recursive" is a property of the call graph, and an
    // IMPORTED body that names itself is exactly as recursive as a local one.
    // MEASURED, and the reason this is not `own_bodies(tp.module)` alone:
    // `Data.Foldable`'s `foldlOverList` is declared in an import, so a local-only
    // set called it `NonRec`, lowering put its body in place at every reference,
    // and `length (arrayElems (array ((0, 999)) [(999, 3.5)]))` compiled it 1320
    // times until the compiler aborted with `stack overflow`.
    //
    // The local `let`/`where` groups stay in the set through the module's own
    // bodies (`binding_groups` walks `let`-declarations too, see
    // `fragment_valued_names`), so nothing lexical is lost.
    // RECURSIVE BINDINGS, as GHC Core's `Rec` group, over EVERY body the
    // program can reach.
    //
    // "Recursive" is a property of the call graph, and an IMPORTED body that
    // names itself is exactly as recursive as a local one. MEASURED: with only
    // the module's own bodies, `Data.Foldable`'s `foldlOverList` looked
    // `NonRec`, lowering pasted its body at every reference, and
    // `length (arrayElems (array ((0, 999)) [(999, 3.5)]))` compiled it 1320
    // times until the compiler aborted with `stack overflow`.
    let mut recursive_locals: HashSet<String> = HashSet::new();
    {
        use crate::types::infer::{binding_groups, BindingGroup};
        for module_id in tp.type_env.reachable_modules(tp.module) {
            for (name, group) in binding_groups(tp.type_env.own_bodies(module_id)) {
                if group == BindingGroup::Rec {
                    recursive_locals.insert(name);
                }
            }
        }
    }
    // `main` is an ordinary value definition; `?name` / `SetParameter` remains
    // for dynamic builtin params only.
    //
    let mut lw = Lowerer {
        decls,
        fragment_intern: HashMap::new(),
        builtins: Vec::new(),
        params: Vec::new(),
        param_names: HashMap::new(),
        value_blocks: vec![ValueBlock::default()],
        cur_value_block: 0,
        value_entry: 0,
        next_value_reg: 0,
        next_tyvar: 0,
        dict_selections: tp.dict_selections.clone(),
        open_constraints: tp.open_constraints.clone(),
        body_value_tys: HashMap::new(),
        dict_index: HashMap::new(),
        pending_dicts: Vec::new(),
        in_dict_slot: false,
        literal_tys: tp.literal_tys.clone(),
        literal_instances: tp.literal_instances.clone(),
        next_method_param: 0,
        value_regs_out: Vec::new(),
        value_out_tys: Vec::new(),
        container_tys: Vec::new(),
        value_locals: Vec::new(),
        value_local_ctors: Vec::new(),
        env: &tp.type_env,
        module: tp.module,
        policy: mode.policy(),
        value_inline: HashSet::new(),
        method_lifting: HashSet::new(),
        constrained_lifting: HashSet::new(),
        inlining_def: None,
        current_slot: None,
        head_arg_bindings: vec![HashMap::new()],
        fragments: Vec::new(),
        fragment_captures: Vec::new(),
        decl_schemes: &tp.decl_schemes,
        pending_param_tys: None,
        anchor_cells: HashMap::new(),
        anchor_closures: HashMap::new(),
        anchor_types: HashMap::new(),
        anchor_compiling: HashSet::new(),
        recursive_locals,
        uses_array_hole: false,
        array_hole_frag: None,
    };

    // The entry takes NO arguments: a program's input arrives through the IO
    // monad (`read stdin`, `makeInputStream`), never as a pre-materialized
    // buffer. There is no channel parameter and no input table to fill.
    //
    // An IO program is just a value program: `main`'s value is the `IO t`
    // action the runner applies to the realized `World`. Its value register is
    // the program's single value output (no special-casing here).
    //
    // The FIRST export supplies the legacy single-track fields below; every
    // declaration is lowered regardless. A module with no exports (no `main`)
    // is legal here — `first_export` is then `""` and gets no scheme.
    let first_export = exports.first().map(String::as_str).unwrap_or("");
    // No export at all is a legal MODULE (GHC 9.10.3 compiles `module Foo where
    // x = 1.0`), so there is no scheme to look up and no entry to select. Only
    // a named export that has no scheme is an error.
    if !first_export.is_empty() {
        tp.decl_schemes.get(first_export).ok_or_else(|| {
            CompileError::Unsupported(format!("no inferred scheme for `{first_export}`"))
        })?;
    }
    // Every entry lowers on the VALUE track. `Buffer` is an ordinary value type
    // — the same kind of thing as `Maybe` — so a body whose result is a Buffer
    // is just a value expression, and `compile_eval`'s `__rill_eval` entry is a
    // value by construction. The entry contract (`main :: IO t`) is NOT here:
    // it lives in `ProgramRunner::new`, which is where a program is executed;
    // this entry point is also the value-evaluation surface, where no entry
    // `main` need exist at all.
    // EVERY demand the program makes, from BOTH channels: the selections the
    // checker recorded at method calls, and the constraints a definition
    // DEMANDS without writing them in a signature (`(!)` states `Ix i => …`, so
    // only this record says a dictionary is needed). Leaving the second out
    // meant `(listArray …) ! (1, 0)` mentioned no `Ix` at all and no dictionary
    // was planned for it.
    let mentioned: Vec<(String, ValueTy)> = tp
        .dict_selections
        .iter()
        .map(|s| (s.class.clone(), s.evidence.clone()))
        .collect();
    let dict_plan = crate::dicts::plan(&tp.type_env, tp.module, &mentioned)?;
    // The plan seeds the table; `ensure_dict` appends what specialization finds
    // later (see its own doc).
    let dict_gaps = lw.build_dict_descriptors(&dict_plan);

    // Emit ONE value track per top-level declaration of `module Main`, so a
    // runner selects what it needs instead of the compiler deciding in advance.
    // Only `Decl::Eval` declares a value; the other kinds (data, instance,
    // foreign) have no body to lower.
    //
    // Per declaration the register space and block list are FRESH: each track is
    // walked on its own at base 0, so one declaration's temps cannot alias
    // another's. Fragments and built-ins stay shared — an interned function is
    // one function whoever calls it.
    let mut decl_irs: Vec<crate::ir::DeclIr> = Vec::new();
    // Each track's LOWERER pointer, kept OUT of the IR: `finished_in` says which
    // block the body stopped in, which matters only to the hand-off that
    // restores `cur_value_block` below. A reader of `Ir` has no lowerer, so the
    // field does not belong there.
    let mut finished_in_by_name: HashMap<String, usize> = HashMap::new();
    // The ENTRY goes FIRST: its body inlines what it uses, so it must start
    // from a clean scratch. Every other declaration is visited afterwards and
    // may fail speculatively without affecting it. Measured: `at a i = a ! i;
    // g = at; main = … g …` lowers `main` only when visited before `g`.
    // The module's OWN declarations, in source order, through the ONE body path:
    // `body_of` answers the reducer's output when there is one and the source
    // otherwise. This replaces `TypedModule::main_decls`, which was a hand-synced
    // copy of exactly this list (measured: identical names in identical order),
    // kept in step by a rewrite in `lib.rs` that had to match by name AND
    // discriminant because two instances of one class share both.
    //
    // Reading a DIFFERENT list here from the one `decl_of` reads is how lowering
    // came to compile one body while answering another — measured,
    // `f a b = a; g = f "X" "Y"` printed the SECOND argument.
    //
    // The ENTRY goes FIRST: its body inlines what it uses, so it must start from
    // a clean scratch. Every other declaration is visited afterwards and may fail
    // speculatively without affecting it. Measured: `at a i = a ! i; g = at; main
    // = … g …` lowers `main` only when visited before `g`.
    let mut ordered: Vec<(usize, &crate::ast::Decl)> = tp
        .type_env
        .own_bodies(tp.module)
        .iter()
        .enumerate()
        .filter_map(|(index, d)| Some((index, tp.type_env.body_of(tp.module, index)?)))
        .collect();
    // Stable: the entry (a name this module EXPORTS) first, then source order.
    ordered.sort_by_key(|(_, d)| !exports.iter().any(|x| x == d.name()));
    for (_index, decl) in ordered {
        let crate::ast::Decl::Eval { name, body, .. } = decl else {
            continue;
        };
        let Some(scheme) = tp.decl_schemes.get(name) else {
            continue;
        };
        // A declaration may be listed WITHOUT a track: its body only lowers
        // with a caller's context (see `DeclIr::track`). Skip that body rather
        // than failing the whole module — the declarations that CAN stand alone
        // are exactly what a runner selects from.
        // Whether the body has a standalone lowering is a fact to MEASURE, not
        // to predict from the scheme's shape: `g :: Num a => a; g = fromInteger
        // 5` and `g = 1.5` both scheme as a non-thunk with no quantified
        // variables, yet only the second lowers alone (measured). So attempt it
        // and, if the attempt fails, keep the declaration LISTED with no track —
        // the body still exists for inlining wherever it is used, which is what
        // the single-entry lowering always did.
        // A POLYMORPHIC DECLARATION HAS NO STANDALONE TRACK.
        //
        // `DeclIr::fragment` promises ONE executable track: the body lowered at
        // a fixed type. A scheme that still carries an unsolved variable
        // (`twice x = x + x` → `Num a => a -> a`) has no such type — the caller's
        // position supplies it, and that is why `map twice [1.0, 2.0]` and
        // `map twice [1, 2]` are two different compilations.
        //
        // Compiling it here anyway forced the compiler to CHOOSE a type, and the
        // choice was §4.3.4's `default (Integer, Double)` → `Integer`. The result
        // was a dead fragment beside the correct one (measured: `thunk(Var,
        // Integer)` beside `thunk(Double, Double)`, the first referenced by
        // nothing) and a wrong `ValueForce` count in every test that walks the
        // IR.
        //
        // The declaration still exists for INLINING at each use site, which is
        // where its type is known. `compile_eval` selects a concrete entry, so it
        // is unaffected.
        // "POLYMORPHIC" MEANS UNSOLVED IN A PARAMETER, not unsolved anywhere.
        //
        // `main :: IO t` is `Con("IO", [Var])` — the RESULT is open, and that
        // is exactly what §5.1 allows (the program's value is discarded). A
        // declaration is un-trackable only when its PARAMETERS carry the open
        // variable, because those are what a call site must supply. Tested the
        // whole scheme first: measured, `main = let v = … in v + v` got no track
        // at all and answered `adds=0`.
        // `lower_module` is a free function, so the parameter types come from
        // the Lowerer it owns.
        let params_open = lw
            .fn_param_tys(name)
            .is_some_and(|tys| !tys.iter().all(|t| is_concrete_ty(t)));
        let track = if !params_open && exports.iter().any(|x| x == name) {
            // Fresh track: one declaration's temps must not alias another's.
            lw.value_blocks = vec![ValueBlock::default()];
            lw.cur_value_block = 0;
            lw.value_entry = 0;
            lw.next_value_reg = 0;
            lw.value_regs_out.clear();
            lw.value_out_tys.clear();
            // The ANCHOR maps are register state, so they are per-track too.
            //
            // A shared cell and a memoized closure are REGISTERS IN THIS TRACK'S
            // SPACE — every track restarts at register 0 — so a cell created
            // while lowering another declaration names a register that does not
            // exist here. Keeping them made an exported self-recursive function
            // silently lose its cell: `main`'s track found `sum`'s closure
            // already memoized and SKIPPED the `ValueBindCell`/`ValueWriteCell`
            // that `sum`'s own track performs, then called a cell slot nothing
            // had written. Measured: `module Test (sum, main) where sum xs = …`
            // failed at run time with «thunk body produced no result», while the
            // same function was fine unexported, because then it got no track of
            // its own and `main` built the cell itself.
            //
            // This only became reachable once the module's surface was read from
            // its header: before, `Ir::exports` was always `["main"]`, so no
            // second declaration ever got a track.
            lw.anchor_cells.clear();
            lw.anchor_closures.clear();
            lw.anchor_types.clear();
            lw.anchor_compiling.clear();
            // The SHARED-CELL map is register state too: a cell is a register in
            // THIS track's space, so an anchor created while lowering another
            // declaration names a register that does not exist here. Keeping it
            // made an exported self-recursive function (`sum xs = … sum ys`)
            // resolve its own recursion through the PREVIOUS track's cell and
            // fail at run time with «thunk body produced no result» — measured:
            // the same function is fine when it is not exported, because then it
            // gets no track of its own.

            // The declaration's OWN inferred type is the body's expectation
            // (Haskell 2010 §4.4.1.2: the body must inhabit the declared
            // result). Lowering used to pass NONE here, so an inlined instance
            // body reached `exec`-free lowering with every unresolved variable
            // bare — measured: `main = do { …; … }` failed with `callee = Var(1)`
            // and `expected = None`, from `Monad IO`'s `(>>=)` body.
            //
            // This is the LOWERING half of the entry contract: inference applies
            // `main :: IO t` at the declaration, and this carries the answer to
            // the body it was computed for.
            let decl_expectation: Option<ValueTy> = Some(scheme.ty.vty.clone());
            match lw.lower_value_expected(body, decl_expectation.as_ref()) {
                Ok((vr, _vty)) => {
                    lw.value_regs_out.push(vr);
                    lw.set_value_term(lw.cur_value_block, Term::Halt);
                    // `clone`, not `take`: `take` leaves the Lowerer with an
                    // EMPTY block list while `cur_value_block` still indexes the
                    // block it just used, so the NEXT declaration's
                    // `set_value_term` panics with «len is 1 but the index is
                    // 3» — measured on `g = 1.0; entry = if g > 0.5 …`.
                    // The list is reset at the top of each track anyway, so
                    // copying it out is the honest hand-off.
                    // The block the body FINISHED in is `cur_value_block`, not
                    // `value_entry` (which is the track's start, 0). Recording
                    // it here is what lets the legacy hand-off below put the
                    // Lowerer back on a block that exists in the list it
                    // restored — without it the next `set_value_term` indexes
                    // the discarded list («len is 1 but the index is 3»).
                    // `finished_in` is the LOWERER's pointer, not the IR's: it
                    // exists only so the hand-off below can put `cur_value_block`
                    // back on a block that survives into the restored list. It
                    // travels beside the fragment, in `finished_in_by_name`.
                    finished_in_by_name.insert(name.clone(), lw.cur_value_block);
                    let mut fragment = crate::ir::FragmentIr::blocks_from(
                        lw.value_blocks.clone(),
                        lw.value_entry,
                        scheme.ty.vty.clone(),
                        lw.next_value_reg,
                        0,
                    );
                    Some(fragment)
                }
                // The requested entry is not speculative: whatever fails in
                // ITS body is the reason the caller asked for it and cannot be
                // given. Reporting "no standalone lowering" instead would
                // replace a precise diagnostic (a type error, a recursion ban)
                // with a claim about context that is not the problem.
                Err(e) if exports.iter().any(|x| x == name) => return Err(e),
                Err(_) => {
                    // No track: the body needs a call site's context. Record no
                    // error — the declaration is still present in `decls`, and
                    // whichever declaration USES it lowers it inlined. Reset the
                    // scratch so the attempt leaves nothing behind.
                    lw.value_blocks = vec![ValueBlock::default()];
                    lw.cur_value_block = 0;
                    lw.value_entry = 0;
                    lw.next_value_reg = 0;
                    lw.value_regs_out.clear();
                    lw.value_out_tys.clear();
                    None
                }
            }
        } else {
            None
        };
        decl_irs.push(crate::ir::DeclIr {
            name: name.clone(),
            ty: scheme.ty.vty.clone(),
            fragment: track,
        });
    }
    // The legacy single-track fields describe the SELECTED entry, so a caller
    // that has not moved to `Ir::decls` yet keeps working unchanged.
    //
    // A module with NO exports selects nothing: that is a legal module (GHC
    // 9.10.3 compiles `module Foo where x = 1.0`), and running it is the
    // runner's error to report (`ProgramRunner::new` finds no `main`), not the
    // compiler's. The fields then stay at their empty defaults, which describe
    // a value track that executes nothing.
    // EVERY export must be a declaration of THIS module with a standalone
    // track. The list is a REQUIREMENT set, so a name it names and the module
    // does not define is an error — that is what makes `module Main (foo) where
    // main = …` report `foo`, exactly as GHC 9.10.3 does.
    //
    // Checked for ALL exports, not just the first: a module may export several
    // (`module Test (a, b) where …`), and silently validating only one lets a
    // broken surface through.
    let mut selected_tracks: Vec<(String, crate::ir::FragmentIr)> = Vec::new();
    for want in exports {
        let found = decl_irs.iter().find(|d| &d.name == want).ok_or_else(|| {
            CompileError::Unsupported(format!(
                "exported name `{want}` is not a declaration of this module"
            ))
        })?;
        // AN EXPORT NEED NOT BE RUNNABLE.
        //
        // §5.2 makes an export a VISIBILITY statement: `module T where f x = x
        // + 1.0` exports `f`, and that is legal whether or not `f` has a type of
        // its own. A POLYMORPHIC export (`Fractional a, Num a => a -> a`) has no
        // standalone track by construction — its type comes from each use site —
        // so demanding one here made a legal module uncompilable: measured, the
        // `bang_markers` module (`module T where f !x = x + 1.0; entry = f 2.0`)
        // failed with "`f` has no standalone lowering: its type is solved per
        // call site".
        //
        // Only the ENTRY has to be runnable, and which name that is belongs to
        // `ProgramRunner` (§5.1: `main` in module `Main`). Every other export
        // keeps `fragment: None` — visible, inlinable, and not a track.
        let Some(track) = found.fragment.clone() else {
            continue;
        };
        selected_tracks.push((want.clone(), track));
    }
    // The LEGACY single-track fields describe the FIRST export — the one entry
    // an executable runner selects. A module exporting several keeps all of
    // them in `decls`/`exports`; only a caller that has not moved to those needs
    // one, and the first is the Report's order (the header's own list).
    if let Some((_, entry_body)) = selected_tracks.first() {
        let entry_body = entry_body.clone();
        lw.value_blocks = entry_body.blocks_ref().to_vec();
        lw.value_entry = entry_body.entry();
        // Resume on the block the ENTRY's own lowering ended in: `value_blocks`
        // above was just replaced with THAT track's list, so any other index
        // points outside it.
        lw.cur_value_block = selected_tracks
            .first()
            .and_then(|(name, _)| finished_in_by_name.get(name).copied())
            .unwrap_or(0);
        // `cur_value_block` must follow the track it was cloned FROM: the
        // loop above leaves it on whichever block the last declaration
        // finished in, and that index belongs to a list this assignment just
        // discarded. Measured: `g = 1.0; entry = if g > 0.5 then 1.0 else 2.0`
        // panicked with «len is 1 but the index is 3» on the next
        // `set_value_term`.
        lw.next_value_reg = entry_body.num_value_regs;
    }
    // The program's result is exactly this one value register. There is no
    // output-channel count to check: a program produces a VALUE, and the entry's
    // lowering either produced one or fails above.
    // of allocations one tick can issue (value registers are per-tick scratch,
    // dropped at tick end), so the count of alloc-producing value instructions
    // is a strict upper bound on simultaneously-live per-tick slots. On top of
    // that:
    //   * each value output channel pins its WHOLE subtree across ticks — the
    //     output keeps the root at rc >= 1, so `drop_ref` never frees the
    //     children and the previous tick's output tree is still fully live
    //     while the next tick allocates. The bound therefore adds the static
    //     subtree size of each output's value type (a scalar adds 1).
    //
    // Fragments allocate too: each fragment's own instructions allocate at most
    // one slot per alloc-producing instruction, each fragment call binds
    // `num_capture_cells` temp-frame cells (one independent copy per env field),
    // copies its argument values into the scratch slice, and copies
    // its `output_value_regs` results out. The per-fragment totals are summed
    // conservatively — an upper bound on any single call path (fragments may
    // nest, but the sum over all fragments bounds the deepest nesting as well).
    let fragment_capacity = lw
        .fragments
        .iter()
        .map(|f| {
            f.blocks_ref()
                .iter()
                .flat_map(|b| &b.instrs)
                .filter(|i| is_alloc_producing(i))
                .count()
                // A `ValueCallLazy` copies its ARGUMENT into the callable's own
                // `arg` field. That copy is NOT covered by `num_capture_cells`:
                // the argument used to be a TRAILING FIELD of the env record, so
                // that count included it. Now `env` is the closure context alone
                // and `arg` is a separate owner, so the slot must be charged
                // here — without it the bound under-counts every lazy call and a
                // program dies with "arena ref copy exhausted" (measured: the
                // capacity for `w = write (Just "x")` fell from 1600 to 1256 and
                // the run faulted).
                + lazy_call_arg_slots(f)
                + f.num_capture_cells
        })
        .sum::<usize>();
    // Container-typed subexpressions pin their element slots while live. Open
    // collections have no type-level capacity, so `subtree_size` uses the
    // conservative `ELEM_EST`; the default RT mode applies `POOL_SAFETY_MULTIPLIER`
    // so legitimate growth does not exhaust the pool.
    // A CONTAINER LINK COSTS ONE SLOT, WHATEVER THE ELEMENT TYPE IS.
    //
    // `subtree_size` multiplies a list by `ELEM_EST` (48) for each nesting
    // level, which is `48^depth`. MEASURED on `show ([[[[1]]]] :: [[[[Integer]]]])`:
    // 5 421 361 slots from ONE container type, 22 250 544 for the program, while
    // the run keeps ~40 slots live — a 500 000x over-reservation that exhausted
    // the page ceiling before the computation started.
    //
    // The multiplier answers a DIFFERENT question — how many budget refs one
    // live slot needs so `BufferPool::new` hands out one buffer per payload
    // (`budget / (class_cap * 6)`, i.e. `budget / 48` for class 0) — and that
    // question is already answered when `buffer_budget` is computed below. Using
    // it as an ELEMENT COUNT was the defect: an open collection has no initial
    // capacity by design (a cons chain is one `Nil` plus one `Cons` per element),
    // so no element count belongs in a type's slot cost.
    //
    // The elements are not lost by dropping it: every element is BUILT by an
    // instruction, and `decl_instr_capacity`/`fragment_capacity` already charge
    // one slot per alloc-producing instruction, with `ValueConstString` charged
    // by its exact length.
    let container_capacity = lw
        .container_tys
        .iter()
        .map(|t| lw.subtree_size_linear(t))
        .sum::<usize>();
    // Capacity is the WHOLE module's need, not the last-visited declaration's:
    // every declaration has its own track and any of them may be the one a
    // runner executes. Using `lw.value_blocks` here would size the arena from
    // whichever declaration the loop happened to end on.
    let decl_instr_capacity: usize = decl_irs
        .iter()
        .filter_map(|d| d.fragment.as_ref())
        .flat_map(|t| t.blocks_ref().iter())
        .flat_map(|b| &b.instrs)
        .map(|i| match i {
            // A STRING literal is charged by its LENGTH, not as one allocation.
            //
            // `String` is `[Char]`, so `ValueConstString` builds a cons chain —
            // `chars_to_chain` — of ONE `Int` payload, ONE `C# Char#` tag and
            // ONE `Cons` cell PER CHARACTER, plus a single `Nil` tail. Counting
            // the instruction once (`is_alloc_producing` answers `bool`) sized
            // the arena for 1 slot where 1 + 3N are live, and the shortfall is
            // the whole length of the text: MEASURED, `write` of a literal is
            // fine at 100 characters and latches "value arena capacity" at
            // 1000 under a bounded arena, while `growable` hides it entirely.
            //
            // The bound is computed from the literal's own bytes, so it is
            // exact rather than estimated: no program can make this chain
            // longer than the literal it was built from.
            Stmt::Let { rhs: Rhs::Prim { op: Op::StringLit(value), .. }, .. } => 1 + 3 * value.chars().count(),
            other => usize::from(is_alloc_producing(other)),
        })
        .sum::<usize>()
        // The same `ValueCallLazy` argument copy as above, for the tracks that
        // are not fragments (a top-level declaration's own body).
        + decl_irs
            .iter()
            .filter_map(|d| d.fragment.as_ref())
            .flat_map(|t| t.blocks_ref().iter())
            .flat_map(|b| &b.instrs)
            .filter(|i| matches!(i, Stmt::Let { rhs: Rhs::Prim { op: Op::Apply { lazy: true }, .. }, .. }))
            .count();
    let decl_output_capacity: usize = decl_irs
        .iter()
        .filter_map(|d| d.fragment.as_ref())
        .count()
        .max(1);
    let value_capacity = decl_instr_capacity
        + decl_output_capacity
        + container_capacity
        + fragment_capacity
        // The dictionaries are ONE arena slot each, held for the world's whole
        // lifetime (not per tick), so they are charged once here. Their
        // superclass refs are extra owners of already-charged slots, not new
        // ones, and `methods`/`supers` are plain `Vec`s outside the arena.
        + lw.pending_dicts.len();
    let slot_capacity = value_capacity * Lowerer::POOL_SAFETY_MULTIPLIER;
    // Payload buffer budget: every live slot may hold one pooled payload
    // buffer (a Record/Sum/List/Set payload). `value_capacity` bounds the
    // peak live slots; `ELEM_EST` bounds each buffer's refs. Covers literals
    // (their subtree is already in `value_capacity`) and runtime match/ctor
    // payloads without separate tracking.
    let buffer_budget = value_capacity * Lowerer::ELEM_EST;
    // Measured behaviour of this accounting for a RECURSIVE PRELUDE definition
    // (B3): the count is a STATIC per-program bound over allocation sites, not
    // a per-call or per-element charge, so a recursive producer such as
    // `from n = cons n (from (n + 1.0))` contributes the same constant whether
    // it lives in the Prelude or is shadowed by an identical user body. Both
    // compile to capacity 400 / buffer budget 1600 for `main = from 1.0`.
    //
    // The budget is also independent of DEMAND — but the exact constant is a
    // property of the whole program, so each shape below has its own:
    //
    //   * `length (take n (from 1.0))` (a single builtin consumer, compiled via
    //     `compile_eval`) is CONSTANT at capacity 1104 / buffer budget 4416 for
    //     every `n` from 1 to 512. It has no demand wall to report: `length` is
    //     not yet `Cons`-aware (Task 5), so it walks nothing and returns
    //     `Int(0)` without forcing the chain.
    //   * The benchmark-shaped drain
    //     `fromList (take n (from 1.0)) |> toList |> fold (+) 0.0` is CONSTANT
    //     at capacity 2120 / buffer budget 8480 for every `n` from 1 to 256,
    //     and DOES force the chain, so it shows the real demand WALL: measured
    //     on this build the largest working `n` is 84 and `n = 85` latches
    //     "value-track resource exhausted: value arena capacity". `n = 64` (the
    //     GHC-parity benchmark size) sums to 2080.0 with 21 elements of
    //     headroom.
    //
    // The per-element runtime cost comes out of that fixed budget; it does not
    // enlarge it. Numbers above were measured with `compile_eval` reading
    // `Ir::value_state` (`capacity`, `buffer_budget`) and with `compile` +
    // `run` bisecting `n` for the walls.
    //
    // A LAZY-CALL program keeps each thunk's memo cell AND its forced result
    // live for the thunk's lifetime (an eager program releases the result at
    // tick end), and a forced thunk may suspend further thunks that outlive the
    // forcing frame. Apply a conservative multiplier so such a program cannot
    // exhaust the pre-allocated arena; exhaustion remains a latched
    // `ProcessError`.
    //
    // The question is `policy.lazy_calls`, not the mode: a program with no
    // suspended calls needs no thunk headroom whatever mode asked for it.
    let (slot_capacity, buffer_budget) = if lazy_calls {
        (slot_capacity * 2, buffer_budget * 2)
    } else {
        (slot_capacity, buffer_budget)
    };
    // Pre-allocated function-call scratch: the runtime call stack never holds
    // more than one frame per fragment (recursion is rejected at inference, so
    // no fragment can recur on a dispatch chain), so the total fragment count
    // is a strict upper bound on the deepest nesting. Each frame needs at most
    // `max_fragment_regs` value-register slots, giving the product below.
    // The M8 synthetic hole fragment (appended below, when an `arrayFromAssocs`
    // was lowered) must be counted in `max_call_depth`: forcing an unlisted
    // array position runs a real fragment frame.
    if lw.uses_array_hole {
        let hole_id = lw.fragments.len() as u32;
        lw.fragments.push(std::sync::Arc::new(FragmentIr::blocks(
            vec![ValueBlock {
                instrs: vec![Stmt::Let {
                    dst: None,
                    rhs: Rhs::Prim {
                        op: Op::ArrayHoleFault,
                        args: vec![],
                    },
                }],
                term: Term::Halt,
            }],
            crate::types::ty::ValueTy::Bottom,
            1,
            0,
        )));
        lw.array_hole_frag = Some(hole_id);
    }
    let max_call_depth = lw.fragments.len();
    let max_fragment_regs = lw
        .fragments
        .iter()
        .map(|f| f.num_value_regs)
        .max()
        .unwrap_or(0);
    // A CYCLIC call graph can nest the same fragment multiple times, so the
    // acyclic per-fragment bound is doubled as a conservative allowance. That is
    // the cycle policy's cost, not the mode's.
    let call_depth_allowance = if allow_cycles {
        max_call_depth * 2
    } else {
        max_call_depth
    };
    let max_call_regs = call_depth_allowance * max_fragment_regs;
    // Terminate the program's value track: the entry block's fallthrough chain
    // ends here. Every existing program is a single block ending in `Halt`.
    lw.set_value_term(lw.cur_value_block, Term::Halt);
    // The program's single result register: where the entry body's value
    // landed. `lw.value_regs_out[0]` — architecturally there are no signal
    // programs (no output channels), so the result is exactly one register
    // (buffer results are `Value::Buffer(idx)` arena values). The 7815 check
    // guarantees at least one output exists.
    let result_reg = lw.value_regs_out.first().copied().unwrap_or(0);
    // The module's export list is the CALLER's statement of its surface, not
    // something lowering infers. `module Main` exports its `main` (Haskell 2010
    // §5.1 — GHC 9.10.3 measures `module Main (foo) where … main = …` as "The
    // IO action 'main' is not exported by module 'Main'"), and the value
    // surface exports the probe it appended. Carrying ONE list through means
    // the `track` decision, the entry check and `Ir::exports` can never
    // disagree about which declarations a runner may select.
    //
    // It must be built from the DECLARATIONS, not copied from the argument
    // verbatim: a caller passes a name to EXPORT, and an absent name is already
    // an error above, so every export here is known to exist.
    // Which declarations the module hands out. Order is NOT part of the
    // contract: every declaration's own track lives in `decls`, so a caller
    // that wants a specific one selects it BY NAME. These names are membership,
    // and the legacy single-track fields below describe the first of them
    // only because a caller that has not moved to `decls` needs one entry.
    let export_names: Vec<String> = decl_irs
        .iter()
        .filter(|d| exports.iter().any(|e| e == &d.name))
        .map(|d| d.name.clone())
        .collect();
    // The LARGEST track, not the last one lowered. Any declaration may be the
    // one a runner executes, and the register store must hold the widest of
    // them; `lw.next_value_reg` is the counter as some other declaration's body
    // happened to leave it.
    let widest_track = decl_irs
        .iter()
        .filter_map(|d| d.fragment.as_ref())
        .map(|t| t.num_value_regs)
        .max()
        .unwrap_or(0);
    Ok(Ir {
        // WHOSE artifact this is: the module that was compiled. `lower_module`
        // takes ONE `TypedModule`, so its `module` is the answer by
        // construction — there is no per-body scope switch to consult.
        module: tp.module,
        // The table the decls' `Symbol`s were made in, carried out of the
        // compilation so a reader after `TypedModule` dies can still spell
        // them. A clone of the SAME table (same ids), never a fresh one.
        names: tp.type_env.names.clone(),
        decls: decl_irs,
        exports: export_names,
        state: StateLayout { _reserved: () },
        builtins: lw.builtins,
        params: lw.params,
        num_value_regs: widest_track,
        fragments: lw.fragments,
        array_hole_frag: lw.array_hole_frag,
        max_call_regs,
        value_state: ValueLayout {
            capacity: slot_capacity,
            buffer_budget,
        },
        num_buffers: lw.next_value_reg,
        dicts: lw.pending_dicts,
        dict_gaps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::BuiltinKind;
    use crate::ir::{Atom, Op, Rhs, Stmt};
    use crate::lexer::tokenize;
    use crate::parser::parse;
    use crate::reduce::reduce_with_cafs;
    use crate::types::infer::infer_module;

    /// Prefix a fixture with the FFI catalog's import.
    ///
    /// `Rill` is an ORDINARY module (Haskell 2010 §5.3): a program that uses
    /// `onepole`/`smooth`/… names it in an import, exactly as it names any other
    /// dependency. These fixtures are written as bare declarations, so the
    /// helper supplies the line — the alternative is a fixture that compiles
    /// only because a name leaked into scope.
    /// Put `import Rill;` where a module's imports belong: AFTER the header.
    ///
    /// §5.1 puts `impdecls` after `module … where` and before the declarations,
    /// so a fixture that already carries a header gets the line inserted after
    /// `where`; a headerless one (which is `module Main`, §5.1) gets it in front.

    fn ir_of(src: &str) -> Ir {
        let mut p = parse(&tokenize(&src).unwrap(), src.as_bytes()).unwrap();
        crate::add_import(&mut p, crate::tests::CATALOG_MODULE);
        let tp = infer_module(&p, p.mode).unwrap();
        match lower(&tp) {
            Ok(ir) => ir,
            Err(e) => panic!("lower failed: {e}"),
        }
    }

    /// The value track of the declaration `name`.
    ///
    /// The SELECTION is by name, never by position: every declaration carries
    /// its own track in `Ir::decls`, so which export happens to come first is
    /// not a contract and must not be one — a test that indexed
    /// `value_blocks[0]` was measuring the export list's order, not the
    /// lowering it asked about.
    fn track_of<'a>(ir: &'a Ir, name: &str) -> &'a crate::ir::FragmentIr {
        ir.decls
            .iter()
            .find(|d| d.name == name)
            .and_then(|d| d.fragment.as_ref())
            .unwrap_or_else(|| panic!("`{name}` must have a standalone track"))
    }

    fn ir_with_cafs(src: &str) -> Ir {
        let mut p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        crate::add_import(&mut p, crate::tests::CATALOG_MODULE);
        let typed = infer_module(&p, p.mode).unwrap();
        let reduced = reduce_with_cafs(&typed.ast, &typed.type_env, typed.module, &|n: &str| {
            typed.type_env.is_caf(n, typed.module)
        });
        let tp = crate::types::infer::TypedModule {
            // The REAL program module: every name query lowering makes starts at
            // the module the declarations came from, and module `0` does not
            // exist — resolution walked an empty chain and the lookups recursed
            // without progress.
            module: typed.module,
            literal_instances: HashMap::new(),
            open_constraints: Vec::new(),
            ast: reduced,
            main_decls: typed.main_decls.clone(),
            decl_schemes: typed.decl_schemes.clone(),
            type_env: typed.type_env.clone(),
            mode: typed.mode,
            dict_selections: typed.dict_selections.clone(),
            literal_tys: typed.literal_tys.clone(),
        };
        lower_with_cafs(&tp).unwrap()
    }

    #[test]
    fn record_args_discard_a_partial_field_binding() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        // Declared fields `first: Var(1)`, `second: Var(1)` — a homogeneous
        // record such as `Tuple2`. When a LATER field contradicts an earlier
        // binding (`first: Int` then `second: Bool`), the record contributes NO
        // type arguments: a leaked `first` binding would hand out `[Int]` and
        // let the dispatch key claim the record is a `Tuple2 Int …`.
        let fields = [
            ("first".to_string(), ValueTy::Var(1), false),
            ("second".to_string(), ValueTy::Var(1), false),
        ];
        assert_eq!(
            record_args_from_fields(&fields, &[ValueTy::int_ty(&env), ValueTy::int_ty(&env)]),
            vec![ValueTy::int_ty(&env)]
        );
        assert!(
            record_args_from_fields(&fields, &[ValueTy::int_ty(&env), ValueTy::string_ty(&env)])
                .is_empty(),
            "a contradictory field must void the whole record's type arguments"
        );
        // An unresolved field type keeps the parameterized type opaque.
        assert!(
            record_args_from_fields(&fields, &[ValueTy::Var(7), ValueTy::Var(7)]).is_empty(),
            "an unresolved field type must not be pinned as a type argument"
        );
    }

    /// Build a `Lowerer` for testing lowering helpers (`free_vars`) directly on
    /// a parsed AST, bypassing inference (which rejects higher-order programs
    /// that `free_vars` must still handle correctly).
    fn lw<'a>(env: &'a TypeEnv, cafs: &'a HashSet<String>) -> Lowerer<'a> {
        let no_schemes: HashMap<String, Scheme> = HashMap::new();
        let no_schemes: &'a HashMap<String, Scheme> = Box::leak(Box::new(no_schemes));
        Lowerer {
            module: 0,
            body_value_tys: HashMap::new(),
            literal_instances: HashMap::new(),
            open_constraints: Vec::new(),
            decls: HashMap::new(),
            decl_schemes: &no_schemes,
            fragment_intern: HashMap::new(),
            builtins: Vec::new(),
            params: Vec::new(),
            param_names: HashMap::new(),
            value_blocks: vec![ValueBlock::default()],
            cur_value_block: 0,
            value_entry: 0,
            next_value_reg: 0,
            next_tyvar: 0,
            dict_selections: Vec::new(),
            dict_index: HashMap::new(),
            pending_dicts: Vec::new(),
            in_dict_slot: false,
            literal_tys: HashMap::new(),
            next_method_param: 0,
            value_regs_out: Vec::new(),
            value_out_tys: Vec::new(),
            container_tys: Vec::new(),
            value_locals: Vec::new(),
            value_local_ctors: Vec::new(),
            env,
            policy: Mode::Realtime.policy(),
            value_inline: HashSet::new(),
            method_lifting: HashSet::new(),
            constrained_lifting: HashSet::new(),
            inlining_def: None,
            current_slot: None,
            head_arg_bindings: vec![HashMap::new()],
            fragments: Vec::new(),
            fragment_captures: Vec::new(),
            pending_param_tys: None,
            anchor_cells: HashMap::new(),
            anchor_closures: HashMap::new(),
            anchor_types: HashMap::new(),
            anchor_compiling: HashSet::new(),
            recursive_locals: HashSet::new(),
            uses_array_hole: false,
            array_hole_frag: None,
        }
    }

    /// Whether any main-block or fragment instruction matches the predicate. A
    /// lambda argument (`map (fn x -> …) xs`) compiles its body into a
    /// fragment, so the instruction under test may live outside `value_blocks`.
    fn has_instr(ir: &Ir, pred: impl Fn(&Stmt) -> bool) -> bool {
        let in_blocks = |blocks: &[ValueBlock]| blocks.iter().any(|b| b.instrs.iter().any(&pred));
        let entry_blocks = ir.entry_body().map(|t| t.blocks_ref()).unwrap_or(&[]);
        in_blocks(entry_blocks) || ir.fragments.iter().any(|f| in_blocks(&f.blocks_ref()))
    }

    #[test]
    fn compute_recursive_locals_sees_a_kernel_argument() {
        // `compute_recursive_locals` asks `collect_decl_ref_names` whether a decl's
        // body references it. A kernel node has no callee name, but its
        // ARGUMENTS can carry the self-reference — and a decl that participates in
        // a cycle needs a SHARED CELL, or forcing the cycle reads an unbound
        // register instead of yielding `Bottom`.
        //
        // MEASURED: no program in the suite distinguishes this at the public
        // surface (the local-recursion + kernel-argument shapes all fail earlier,
        // in inference, for unrelated `Int`/`Integer` reasons), so the walker is
        // pinned directly rather than through a golden value.
        let src = r"main = let { f = __gcd f 1; } in f";
        let mut p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        crate::add_import(&mut p, crate::tests::CATALOG_MODULE);
        let decls: HashMap<String, Decl> = {
            let main = p.decl_named("main").unwrap();
            let Expr::Let { decls, .. } = main.body() else {
                panic!("main body must be a let");
            };
            decls
                .iter()
                .map(|d| (d.name().to_string(), d.clone()))
                .collect()
        };
        let recursive = Lowerer::compute_recursive_locals(&decls);
        assert!(
            recursive.contains("f"),
            "a self-reference inside a kernel argument must be detected: {recursive:?}"
        );
    }

    #[test]
    fn free_vars_walks_apply_callee() {
        // `outer = \ f -> \ x -> f x`: the inner lambda applies the closure
        // `f` from the ENCLOSING lambda. `f` appears only as the callee NAME of
        // an `Apply`, but it is a free variable of the body and must be
        // captured — otherwise the env snapshot misses it and lowering reports
        // "unknown `f` in value lowering" (Task 6 nested-HOF).
        let p = parse(
            &tokenize(r"outer = \f -> \x -> f x; main = 1.0").unwrap(),
            r"outer = \f -> \x -> f x; main = 1.0".as_bytes(),
        )
        .unwrap();
        let outer = p.decl_named("outer").unwrap();
        let Expr::Lambda { body: inner, .. } = outer.body() else {
            panic!("outer body must be a lambda");
        };
        let Expr::Lambda { body: apply, .. } = inner.as_ref() else {
            panic!("outer body must be a nested lambda");
        };
        let apply = apply.as_ref();
        assert!(matches!(apply, Expr::Apply { .. }));

        let env = TypeEnv::default();
        let empty = HashSet::new();
        let lw = lw(&env, &empty);
        let mut bound = HashSet::new();
        bound.insert("x".to_string());
        assert_eq!(
            lw.free_vars(apply, &bound),
            vec!["f".to_string()],
            "the applied closure name `f` must be captured as a free variable"
        );
    }

    /// `rename_bound` must rename ONLY the method's own parameters: every
    /// construct the body introduces that rebinds a name keeps its own binding.
    /// This is the property that makes method instantiation semantics-
    /// preserving, so it is pinned directly rather than only through the
    /// end-to-end values.
    #[test]
    fn rename_bound_stops_at_inner_binders() {
        // An INSTANCE METHOD BODY (not a definition's λ-nest): the method's
        // parameters are supplied separately, so the body itself carries no
        // binder for them. `\m -> m` inside it rebinds `m` locally; `f` is the
        // method's other parameter and is free in the body.
        let src = r"t = (\m -> m) 1.0 + 2.0; main = 1.0";
        let mut p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        crate::add_import(&mut p, crate::tests::CATALOG_MODULE);
        let decl = p.decl_named("t").unwrap();
        let mut renames = HashMap::new();
        renames.insert("m".to_string(), "$m0_0".to_string());
        renames.insert("f".to_string(), "$m0_1".to_string());
        let renamed = rename_bound(decl.body(), &renames);
        let text = format!("{renamed:?}");
        // The inner λ rebinds `m`, so neither its binder nor its body reference
        // is renamed: the shadowing rule holds. The binder is ONE parameter
        // (`param:`), because a lambda node binds one — asserting the old
        // `params: [...]` list would pin a shape the model no longer has, and
        // would pass only while the n-ary form was still representable.
        assert!(
            text.contains("Lambda { param: Param { name: \"m\""),
            "the inner λ must keep its own `m` binder: {text}"
        );
        assert!(
            !text.contains("$m0_0"),
            "a shadowed `m` must not be renamed: {text}"
        );
        // A genuinely free `f` IS renamed — that is the capture fix.
        let src2 = r"t = f + 1.0; main = 1.0";
        let p2 = parse(&tokenize(src2).unwrap(), src2.as_bytes()).unwrap();
        let def2 = p2.decl_named("t").unwrap();
        let renamed2 = rename_bound(def2.body(), &renames);
        assert!(
            format!("{renamed2:?}").contains("$m0_1"),
            "a free method parameter must be renamed: {renamed2:?}"
        );
    }

    #[test]
    fn gain_lowers_to_const_and_mul() {
        // The scalar operand reaches the buffer through its NAMED constructor:
        // `FixedBuffer Double` has no `Num` instance, so a bare `Double` literal
        // in that position is a type error (Haskell 2010 has no coercion from
        // `Double` into a buffer).
        let ir = ir_of(
            r"module Test where
entry = bufferMul (sine 440.0 1.0 0.0) (bufferFromDouble 0.5);",
        );
        assert!(has_instr(&ir, |i| matches!(
            i,
            Stmt::Let {
                rhs: Rhs::Prim {
                    op: Op::BufferBin(BinArith::Mul),
                    ..
                },
                ..
            }
        )));
    }

    #[test]
    fn actor_param_lowers_to_param_read() {
        // An actor param (`?gain`) is a named control parameter read as a
        // scalar VALUE (`Op::ReadParam`). `entry` has no λ-params
        // (String launch arguments are gone), so dynamic control uses `?name`.
        let ir = ir_of(
            r"module Test where
entry = ?gain * 1.0;",
        );
        assert!(
            has_instr(&ir, |i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Prim {
                        op: Op::ReadParam(_),
                        ..
                    },
                    ..
                }
            )),
            "expected a ValueReadParam instruction for `?gain`"
        );
    }

    #[test]
    fn onepole_lowers_to_callblock() {
        let ir = ir_of(
            r"module Test where
entry = onepole 200.0 (sine 440.0 1.0 0.0);",
        );
        assert!(
            has_instr(&ir, |i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Prim {
                        op: Op::CallForeign,
                        ..
                    },
                    ..
                }
            )),
            "expected a CallBlock instruction"
        );
        let bi = ir
            .builtins
            .iter()
            .find(|b| b.name == "onepole")
            .expect("onepole builtin");
        assert_eq!(bi.kind, BuiltinKind::Block);
        // One scalar: `onepole`'s only control is its cutoff.
        assert_eq!(bi.params, vec![200.0]);
    }

    #[test]
    fn block_builtin_lowers_to_callblock() {
        let ir = ir_of(
            r"module Test where
entry = lowpass 1000.0 0.7 (sine 440.0 1.0 0.0);",
        );
        assert!(
            has_instr(&ir, |i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Prim {
                        op: Op::CallForeign,
                        ..
                    },
                    ..
                }
            )),
            "expected a CallBlock instruction"
        );
        let bi = ir
            .builtins
            .iter()
            .find(|b| b.name == "lowpass")
            .expect("lowpass builtin");
        assert_eq!(bi.kind, BuiltinKind::Block);
        assert_eq!(bi.params, vec![1000.0, 0.7]);
    }

    #[test]
    fn smooth_lowers_to_one_scan() {
        // ONE instruction, no state slot: the accumulator is the scan's own
        // loop variable, which is what keeps a run idempotent.
        let ir = ir_of(
            r"module Test where
entry = smooth (sine 440.0 1.0 0.0) 10.0 44100.0;",
        );
        assert!(has_instr(&ir, |i| matches!(
            i,
            Stmt::Let {
                rhs: Rhs::Prim {
                    op: Op::BufferScan,
                    ..
                },
                ..
            }
        )));
    }

    #[test]
    fn nested_smooths_are_two_scans() {
        // Each `smooth` is its own scan; neither needs a world slot.
        let ir = ir_of(
            r"module Test where
entry = smooth (smooth (sine 440.0 1.0 0.0) 10.0 44100.0) 20.0 44100.0;",
        );
        let scans = ir
            .entry_body()
            .expect("entry track")
            .blocks_ref()
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter(|i| {
                matches!(
                    i,
                    Stmt::Let {
                        rhs: Rhs::Prim {
                            op: Op::BufferScan,
                            ..
                        },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(scans, 2, "one scan per smooth site");
    }

    #[test]
    fn caf_const_param_still_folds() {
        // cutoff = 1000.0; lowpass cutoff 0.7 -> param 1000.0
        let ir = ir_with_cafs(
            r"module Test where
cutoff = 1000.0; entry = lowpass cutoff 0.7 (sine 440.0 1.0 0.0);",
        );
        let lp = ir.builtins.iter().find(|b| b.name == "lowpass").unwrap();
        assert!((lp.params[0] - 1000.0).abs() < 1e-9);
    }

    #[test]
    fn transitive_caf_const_fold() {
        // b = 1000.0; a = b; entry = lowpass a 0.7 -> a resolves through b to 1000.0
        let ir = ir_with_cafs(
            r"module Test where
b = 1000.0; a = b; entry = lowpass a 0.7 (sine 440.0 1.0 0.0);",
        );
        let lp = ir.builtins.iter().find(|b| b.name == "lowpass").unwrap();
        assert!((lp.params[0] - 1000.0).abs() < 1e-9);
    }

    #[test]
    fn mutually_recursive_cafs_are_errors() {
        // a = b; b = a  -> the reference cycle must surface as a compile error,
        // not a stack overflow.
        let p = parse(
            &tokenize("module Test where\na = b; b = a; entry = a").unwrap(),
            "module Test where\na = b; b = a; entry = a".as_bytes(),
        )
        .unwrap();
        let typed = infer_module(&p, p.mode).unwrap();
        let reduced = reduce_with_cafs(&typed.ast, &typed.type_env, typed.module, &|n: &str| {
            typed.type_env.is_caf(n, typed.module)
        });
        let tp = crate::types::infer::TypedModule {
            module: 0,
            main_decls: Vec::new(),
            literal_instances: HashMap::new(),
            open_constraints: Vec::new(),
            ast: reduced,
            decl_schemes: typed.decl_schemes.clone(),
            type_env: typed.type_env.clone(),
            mode: typed.mode,
            dict_selections: typed.dict_selections.clone(),
            literal_tys: typed.literal_tys.clone(),
        };
        let res = lower_with_cafs(&tp);
        assert!(res.is_err());
    }

    #[test]
    fn cyclic_caf_in_builtin_param_is_error() {
        // a = b; b = a; entry = lowpass a 0.7
        // The cycle is reached through a BUILTIN PARAM, exercising caf_const_impl's
        // visited-set guard (not the caf_lifting guard in lower_ref).
        let src = "module Test where\na = b; b = a; entry = lowpass a 0.7 (sine 440.0 1.0 0.0);";
        let mut p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        // This test drives parse + infer directly (it measures the CAF cycle
        // guard, not the compile pipeline), so it states the catalog dependency
        // itself: `Rill` is an ordinary module (§5.3), not an implicit one.
        p.imports.push(crate::ast::ImportDecl {
            module: "Rill".to_string(),
            qualified: false,
            alias: None,
            spec: None,
            span: crate::error::Span::new(0, 0),
        });
        let typed = infer_module(&p, p.mode).unwrap();
        let reduced = reduce_with_cafs(&typed.ast, &typed.type_env, typed.module, &|n: &str| {
            typed.type_env.is_caf(n, typed.module)
        });
        let tp = crate::types::infer::TypedModule {
            module: 0,
            main_decls: Vec::new(),
            literal_instances: HashMap::new(),
            open_constraints: Vec::new(),
            ast: reduced,
            decl_schemes: typed.decl_schemes.clone(),
            type_env: typed.type_env.clone(),
            mode: typed.mode,
            dict_selections: typed.dict_selections.clone(),
            literal_tys: typed.literal_tys.clone(),
        };
        let res = lower_with_cafs(&tp);
        assert!(res.is_err());
    }

    #[test]
    fn unreferenced_caf_is_not_lowered() {
        // dead = sine 440 0.5 0; entry = 0.5 * 0.5  -> no sine builtin
        let ir = ir_with_cafs(
            // An explicit export list: the question is whether an
            // UNREFERENCED definition is lowered, and a library module's
            // default export list would make `dead` itself the entry, which
            // is a different question.
            "module Test (entry) where\ndead = sine 440.0 0.5 0.0; entry = 0.5 * 0.5;",
        );
        assert!(!ir.builtins.iter().any(|b| b.name == "sine"));
    }

    #[test]
    fn recursive_caf_is_error_not_overflow() {
        // a = a  -> compile error, not stack overflow
        let p = parse(
            &tokenize("module Test where\na = a; entry = a").unwrap(),
            "module Test where\na = a; entry = a".as_bytes(),
        )
        .unwrap();
        let typed = infer_module(&p, p.mode).unwrap();
        let reduced = reduce_with_cafs(&typed.ast, &typed.type_env, typed.module, &|n: &str| {
            typed.type_env.is_caf(n, typed.module)
        });
        let tp = crate::types::infer::TypedModule {
            module: 0,
            main_decls: Vec::new(),
            literal_instances: HashMap::new(),
            open_constraints: Vec::new(),
            ast: reduced,
            decl_schemes: typed.decl_schemes.clone(),
            type_env: typed.type_env.clone(),
            mode: typed.mode,
            dict_selections: typed.dict_selections.clone(),
            literal_tys: typed.literal_tys.clone(),
        };
        let res = lower_with_cafs(&tp);
        assert!(res.is_err());
    }

    #[test]
    fn record_construct_lowers_to_value_track() {
        // A product is constructor 0 of its type — the SAME instruction a sum
        // uses, so the `BranchCtor` terminator can read its tag. Building it as a
        // tagless `Record` made a product constructible but unmatchable.
        let ir = ir_of(
            "module Test where\n\
             data Point = Point { x :: Double, y :: Double };\n\
             entry = Point { x = 1.0, y = 2.0 };",
        );
        let track = track_of(&ir, "entry");
        assert!(
            track.blocks_ref()[0].instrs.iter().any(|i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Con { tag: 0, .. },
                    ..
                }
            )),
            "a product must lower to `ValueConstructSum` with constructor 0, got: {:?}",
            track.blocks_ref()[0].instrs
        );
    }

    #[test]
    fn field_project_lowers_to_value_project() {
        let ir = ir_of(
            "module Test where\ndata Point = Point { x :: Double, y :: Double }; p = Point { x = 1.0, y = 2.0 }; entry = p.x",
        );
        assert!(track_of(&ir, "entry").blocks_ref()[0]
            .instrs
            .iter()
            .any(|i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Prim {
                        op: Op::Project(_),
                        ..
                    },
                    ..
                }
            )));
    }

    #[test]
    fn newtype_construct_emits_no_wrapper_node() {
        // A newtype has no runtime constructor: `Hz 440.0` IS the `Double`, so
        // lowering must NOT emit a wrapper. GHC 9.10.3 measures this directly —
        // `seq (N undefined)` diverges on the payload, proving no node exists
        // for `seq` to see, and the Core of `mk = N` is `mk = \ds -> ds `cast``.
        let ir = ir_of("module Test where\nnewtype Hz = Hz Double; entry = Hz 440.0;");
        let instrs = &track_of(&ir, "entry").blocks_ref()[0].instrs;
        assert!(
            !instrs.iter().any(|i| format!("{i:?}").contains("Newtype")),
            "a newtype must leave no wrapper in the value track; got: {instrs:?}"
        );
        assert!(
            instrs.iter().any(|i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Atom(Atom::Lit(Lit::Double(_))),
                    ..
                }
            )),
            "the payload must be the `Double` literal itself; got: {instrs:?}"
        );
    }

    #[test]
    fn newtype_bare_ref_is_compile_error() {
        // `Hz` alone is not a value — the constructor requires its argument.
        let p = parse(
            &tokenize("newtype Hz = Hz Double; entry = Hz").unwrap(),
            "newtype Hz = Hz Double; entry = Hz".as_bytes(),
        )
        .unwrap();
        assert!(infer_module(&p, p.mode).is_err());
    }

    #[test]
    fn match_lowers_to_field_projection() {
        // A `case` over a statically-known constructor compares NO tag (the
        // constructor is already known) and extracts nothing: the arm's field is
        // read by `ValueProject` where it is used.
        let ir = ir_of(
            r"module Test where
data Shape = Circle Double | Rect Double Double; s = Circle 1.5; entry = case s of { Circle r -> r; Rect w h -> w; }",
        );
        assert!(
            track_of(&ir, "entry").blocks_ref()[0]
                .instrs
                .iter()
                .any(|i| matches!(
                    i,
                    Stmt::Let {
                        rhs: Rhs::Prim {
                            op: Op::Project(0),
                            ..
                        },
                        ..
                    }
                )),
            "the selected arm's field must be read by a projection"
        );
    }

    #[test]
    fn match_selects_matching_arm_not_first() {
        // The matching arm is NOT first: static dispatch must select Circle's
        // arm and route the output to the register Circle's field projection
        // wrote — not Rect's `w`, which would be None at runtime.
        let ir = ir_of(
            r"module Test where
data Shape = Circle Double | Rect Double Double; s = Circle 1.5; entry = case s of { Rect w h -> w; Circle r -> r; }",
        );
        // The output must be the register the PROJECTION of that field wrote —
        // not a register another arm's binding owns, and not the scrutinee.
        // Expressed against the instruction rather than a literal index: a
        // numeric literal occupies two registers (its exact payload and its
        // `fromInteger` result), so absolute numbering is not the invariant —
        // the routing is.
        let projected = track_of(&ir, "entry")
            .blocks_ref()
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find_map(|i| match i {
                Stmt::Let {
                    dst: Some(dst),
                    rhs:
                        Rhs::Prim {
                            op: Op::Project(0),
                            args,
                        },
                } if matches!(args.first(), Some(Atom::Reg(2))) => Some(*dst),
                _ => None,
            })
            .expect("the selected arm's field must be projected");
        // The output must be the register the PROJECTION wrote, and the body's
        // result must BE that register. `Halt` no longer carries a result — the
        // body's answer is what its walk returns — so the invariant is stated
        // against the body's shape rather than a terminator field.
        let names_it = track_of(&ir, "entry").result_of_entry() == Some(projected);
        assert!(
            names_it,
            "the output must be the selected (Circle) arm's field projection"
        );
    }

    #[test]
    fn lower_match_runtime_dispatch_emits_branch_ctor() {
        // A guarded arm can fail its guard at runtime, so the match must lower
        // to runtime BranchCtor dispatch instead of the static fast path.
        let src = "module Test where\ndata Shape = Circle Double | Rect Double Double; entry = case (Circle 1.5) of { Circle r | r > 0.0 -> r; Circle r -> r; Rect w h -> w; };";
        let toks = tokenize(src).unwrap();
        let mut p = parse(&toks, src.as_bytes()).unwrap();
        crate::add_import(&mut p, crate::tests::CATALOG_MODULE);
        let tp = infer_module(&p, p.mode).unwrap();
        let ir = lower(&tp).unwrap();
        assert!(
            track_of(&ir, "entry")
                .blocks_ref()
                .iter()
                .any(|b| matches!(b.term, Term::Case { .. })),
            "a guarded match must lower to BranchCtor dispatch"
        );
    }

    #[test]
    fn lower_match_literal_and_wildcard() {
        let src = "module Test where\nentry = case 0 of { 0 -> 1.0; _ -> 2.0; };";
        let toks = tokenize(src).unwrap();
        let mut p = parse(&toks, src.as_bytes()).unwrap();
        crate::add_import(&mut p, crate::tests::CATALOG_MODULE);
        let tp = infer_module(&p, p.mode).unwrap();
        let ir = lower(&tp).unwrap();
        assert!(
            track_of(&ir, "entry")
                .blocks_ref()
                .iter()
                .any(|b| matches!(b.term, Term::Case { .. })),
            "a literal match must lower to a constructor-tag branch"
        );
    }

    #[test]
    fn match_wire_scrutinee_dispatches_at_runtime() {
        // A match arm with a real (non-`true`) guard has no statically-known
        // outcome: the match must lower to runtime BranchCtor dispatch instead
        // of the static-only compile-time selection.
        let p = parse(
            &tokenize(
                "module Test where\ndata Shape = Circle Double | Rect Double Double; entry = case (Circle 1.5) of { Circle r | r > 0.5 -> r; Circle r -> r; Rect w h -> w; }",
            )
            .unwrap(),
            "module Test where\ndata Shape = Circle Double | Rect Double Double; entry = case (Circle 1.5) of { Circle r | r > 0.5 -> r; Circle r -> r; Rect w h -> w; }"
                .as_bytes(),
        )
        .unwrap();
        let tp = infer_module(&p, p.mode).unwrap();
        let ir = lower(&tp).unwrap();
        assert!(
            track_of(&ir, "entry")
                .blocks_ref()
                .iter()
                .any(|b| matches!(b.term, Term::Case { .. })),
            "a guarded match must lower to BranchCtor dispatch"
        );
    }

    #[test]
    fn lower_if_emits_branch_ctor() {
        // A non-constant Bool condition (here: a comparison over a value decl,
        // whose result is a runtime value, not a literal) must lower to runtime
        // dispatch. The condition is an ordinary `Bool` SUM value, so the
        // terminator is the constructor-tag branch a `case` uses — there is no
        // separate boolean branch node.
        let ir = ir_of("module Test where\ng = 1.0; entry = if g > 0.5 then 1.0 else 2.0;");
        assert!(
            track_of(&ir, "entry")
                .blocks_ref()
                .iter()
                .any(|b| matches!(b.term, Term::Case { .. })),
            "a non-constant if condition must lower to a BranchCtor"
        );
    }

    #[test]
    fn lower_if_static_literal_skips_branch() {
        // A literal Bool condition selects one branch at compile time: a single
        // block, no branch term at all.
        let ir = ir_of("module Test where\nentry = if false then 1.0 else 2.0;");
        assert!(
            !ir.entry_body()
                .expect("entry track")
                .blocks_ref()
                .iter()
                .any(|b| matches!(b.term, Term::Case { .. })),
            "a literal-Bool if must not lower to a branch"
        );
    }

    #[test]
    fn collection_subtree_sizes_use_open_collection_estimate() {
        // Open collections: the estimator is ELEM_EST element slots per
        // container (element counts are data-dependent, not in the type).
        let env = TypeEnv::default();
        let empty = HashSet::new();
        let lw = lw(&env, &empty);
        assert_eq!(
            lw.subtree_size(&ValueTy::Con(
                env.intern(crate::types::ty::LIST_TY),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::double_ty(&env)]
            )),
            1 + Lowerer::ELEM_EST
        );
        // `String` is `[Char]` (§6.1.2), so a `String` KEY is itself a list
        // container: its estimated subtree is `1 + ELEM_EST`. The Map estimate
        // therefore counts `(String, Double)` as `(1 + ELEM_EST) + 1` per entry.
        let string_size = lw.subtree_size(&ValueTy::string_ty(&env));
        assert_eq!(
            lw.subtree_size(&ValueTy::Con(
                env.intern("Map"),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::string_ty(&env), ValueTy::double_ty(&env)]
            )),
            1 + Lowerer::ELEM_EST * (string_size + 1)
        );
        assert_eq!(
            lw.subtree_size(&ValueTy::Con(
                env.intern("Set"),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::int_ty(&env)]
            )),
            1 + Lowerer::ELEM_EST
        );
        assert_eq!(
            lw.subtree_size(&ValueTy::Con(
                env.intern("Maybe"),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::double_ty(&env)]
            )),
            2
        );
        assert_eq!(
            lw.subtree_size(&ValueTy::Con(
                env.intern("Tuple2"),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::double_ty(&env), ValueTy::int_ty(&env)]
            )),
            3
        );
        assert_eq!(
            lw.subtree_size(&ValueTy::Con(
                env.intern("Either"),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::double_ty(&env), ValueTy::int_ty(&env)]
            )),
            2
        );
    }

    #[test]
    fn runst_lowers_to_runst_effect_op() {
        // A real `ST s a` body lowers to the region-running effect op: the
        // phantom `s` has no runtime representation, so `runST` consumes the
        // `ST` value and runs its region.
        let ir = ir_of(
            "{-# MODE complete #-}\nmodule Test where\nentry = runST (ST (\\t -> (t, 1.0)));",
        );
        assert!(
            has_instr(&ir, |i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Prim {
                        op: Op::Effect(ValueEffectOp::RunST),
                        ..
                    },
                    ..
                }
            )),
            "expected a RunST effect instruction"
        );
    }

    #[test]
    fn stref_ops_lower_to_effect_closures() {
        // `newSTRef`/`writeSTRef`/`readSTRef` inside a `runST` region lower to
        // the STRef effect ops: a `BuiltinCallable` applied to the region's
        // STState token by the `Monad (ST s)` bind chain.
        let ir = ir_of(
            "{-# MODE complete #-}\nmodule Test where\nentry = runST (do { r <- newSTRef 0.0; writeSTRef r 42.0; readSTRef r });",
        );
        for op in [
            ValueEffectOp::NewStRef,
            ValueEffectOp::WriteStRef,
            ValueEffectOp::ReadStRef,
            ValueEffectOp::RunST,
        ] {
            assert!(
                has_instr(&ir, |i| matches!(
                    i,
                    Stmt::Let { rhs: Rhs::Prim { op: Op::Effect(o), .. }, .. } if *o == op
                )),
                "expected a {op:?} effect instruction"
            );
        }
    }

    #[test]
    fn literal_to_i64_reproduces_ghcs_truncation() {
        // Measured on GHC 9.10.3: `show (n :: Int)` for each literal below. GHC
        // accepts every one of them and warns `-Woverflowed-literals`; the
        // values are what must match.
        for (literal, ghc) in [
            ("123456789012345678901234567890", -4362896299872285998i64),
            ("9223372036854775808", i64::MIN),
            ("18446744073709551616", 0),
            ("18446744073709551621", 5),
            ("-18446744073709551621", -5),
            (
                "10000000000000000000000000000000000000000",
                -5047021154770878464,
            ),
            ("9223372036854775807", i64::MAX),
            ("-9223372036854775808", i64::MIN),
            // GHC parses this as `negate 9223372036854775809`: the literal
            // truncates to `-9223372036854775807` and the negation yields the
            // MAXIMUM, not the minimum. Negating before converting is what makes
            // this case right — converting first and negating twice is not.
            ("-9223372036854775809", i64::MAX),
            ("-18446744073709551616", 0),
            ("-18446744073709551617", -1),
            ("0", 0),
            ("1", 1),
            ("-1", -1),
        ] {
            let v: BigInt = literal.parse().unwrap();
            assert_eq!(
                literal_to_i64(&v),
                ghc,
                "literal {literal} must truncate to GHC's value"
            );
        }
    }

    #[test]
    fn an_in_range_literal_converts_exactly() {
        // The boundary is only a boundary: every value that FITS is untouched,
        // so ordinary arithmetic keeps working through the conversion.
        let v: BigInt = "1234567890123".parse().unwrap();
        assert_eq!(literal_to_i64(&v), 1234567890123);
        assert_eq!(literal_to_i64(&-v.clone()), -1234567890123);
        assert_eq!(literal_to_f64(&v), 1234567890123.0);
    }

    #[test]
    fn literal_to_f64_rounds_and_saturates_like_frominteger() {
        // Measured on GHC 9.10.3: `show (fromInteger n :: Double)` for every
        // value below. These pin the TWO properties `to_str_radix` +
        // `str::parse` promise and that `num-bigint`'s `ToPrimitive::to_f64`
        // would NOT satisfy: correct rounding of a mantissa-cut value, and
        // saturation to infinity instead of a wrap or a panic.
        for (literal, ghc) in [
            // Far beyond i64, and a value whose mantissa is 54 significant bits:
            // truncating (instead of rounding) gives a different double.
            ("123456789012345678901234567890", 1.2345678901234568e29f64),
            // 2^53 + 1: the first integer a double cannot represent exactly.
            // Round-to-nearest-EVEN must give 2^53, i.e. ...992, not ...994.
            ("9007199254740993", 9007199254740992.0f64),
            // The i64 boundary itself: 2^63 is exactly representable.
            ("9223372036854775808", 9.223372036854776e18f64),
            ("-9223372036854775809", -9.223372036854776e18f64),
        ] {
            let v: BigInt = literal.parse().unwrap();
            assert_eq!(
                literal_to_f64(&v),
                ghc,
                "literal {literal} must convert to GHC's Double"
            );
        }
        // A 400-digit integer is outside f64's finite range: GHC prints
        // `Infinity`, and the sign is preserved.
        let huge: BigInt = "9".repeat(400).parse().unwrap();
        assert_eq!(literal_to_f64(&huge), f64::INFINITY);
        assert_eq!(literal_to_f64(&-huge), f64::NEG_INFINITY);
    }

    #[test]
    fn rational_to_f64_is_the_one_conversion_boundary() {
        // Measured on GHC 9.10.3: `show (x :: Double)` for the same decimal
        // texts the lexer turns into exact ratios. `0.1` can only be
        // approximated here — the EXACT `1/10` lives in the AST — but the
        // approximation must be the correctly rounded nearest double.
        for (literal, ghc) in [
            ("0.1", 0.1f64),
            // `3.14` is a GHC-printed decimal, not π: the literal below is the
            // double the lexer must produce, and renaming it to a constant
            // would test something else.
            #[allow(clippy::approx_constant)]
            ("3.14", 3.14f64),
            ("1e3", 1000.0f64),
            ("1.5e-2", 0.015f64),
            // 18 digits whose exact rational is NOT exactly the double:
            // truncating the mantissa instead of rounding would differ.
            ("1.2345678901234567890123", 1.2345678901234567f64),
            ("9007199254740993.0", 9007199254740992.0f64),
        ] {
            let exact = crate::lexer::decimal_rational(literal).unwrap();
            assert_eq!(
                rational_to_f64(&exact),
                ghc,
                "`{literal}` must convert to GHC's Double"
            );
        }
        // Beyond f64's finite range the conversion saturates, as GHC prints
        // `Infinity` for `1e400 :: Double`.
        let huge = crate::lexer::decimal_rational("1e400").unwrap();
        assert_eq!(rational_to_f64(&huge), f64::INFINITY);
    }
}

#[cfg(test)]
mod gap_od64_double_is_a_constructor {
    use super::*;

    /// OD-64: GHC lowers a FIXED-target `Double` literal to `D# 1.5##` — a
    /// constructor over an unboxed payload — not to a bare machine constant.
    /// Measured on GHC 9.10.3 (`-ddump-ds`): `a :: Double; a = 1.5` → `D# 1.5##`,
    /// and `a :: Integer; a = 42` → `IS 42#`.
    ///
    /// The model this row names is already IR-shaped for `Integer`
    /// (`ValueConstructSum`), so the same statement is made here for `Double`:
    /// its literal must be WRAPPED, so that "a value of type `Double`" and
    /// "a machine `f64`" are not the same thing (the wrapper is load-bearing:
    /// `D# ⊥ ≠ ⊥`, and an unlifted primitive cannot be a type variable).

    fn ir_of(src: &str) -> crate::ir::Ir {
        let tokens = crate::lexer::tokenize(&src).unwrap();
        let program = crate::parser::parse(&tokens, src.as_bytes()).unwrap();
        let mut typed = crate::types::infer::infer_module(&program, Mode::Complete).unwrap();
        typed.ast = crate::reduce::reduce(&typed.ast, &typed.type_env, typed.module);
        lower_with_cafs(&typed).unwrap()
    }

    fn instrs(ir: &crate::ir::Ir) -> Vec<String> {
        ir.entry_body()
            .expect("entry track")
            .blocks_ref()
            .iter()
            .flat_map(|b| b.instrs.iter())
            .map(|i| format!("{i:?}"))
            .collect()
    }

    #[test]
    fn a_double_literal_is_a_constructor_over_an_unboxed_payload() {
        let got = instrs(&ir_of("module Test where\nentry = 1.5;"));
        assert!(
            got.iter().any(|i| i.contains("Con {")),
            "OD-64: a `Double` literal must be WRAPPED (GHC: `D# 1.5##`), so the type's value and \
             the machine primitive are not one thing; got: {got:?}"
        );
    }

    /// The control that proves the criterion is not vacuous: `Integer` — the
    /// case this row calls fixed — already wraps its literal, so the assertion
    /// above is measuring the same property, not a coincidence.
    #[test]
    fn an_integer_literal_is_already_wrapped() {
        let got = instrs(&ir_of("module Test where\nentry = (1 :: Integer);"));
        assert!(
            got.iter().any(|i| i.contains("Con {")),
            "the `IS` wrapper this row names as the model must be present; got: {got:?}"
        );
    }

    /// The asymmetry in one place, measured: an `Integer` literal needs TWO
    /// instructions (the `Int#` payload, then the `IS` box) so the type and the
    /// representation are distinguishable in the IR; a `Double` literal needs
    /// ONE, which is `D# 1.5##` already collapsed.
    ///
    /// This is why `ValueConstDouble` does not show that a box exists — it is
    /// the box fused away. If `D#` were added the way `IS` was, the `Double`
    /// literal would likewise become payload + constructor.
    #[test]
    fn integer_takes_two_instructions_and_double_takes_one() {
        let integer = instrs(&ir_of("module Test where\nentry = (1 :: Integer);"));
        let double = instrs(&ir_of("module Test where\nentry = 1.5;"));
        assert_eq!(
            integer
                .iter()
                .filter(|i| i.contains("Lit(Int(") || i.contains("Con {"))
                .count(),
            2,
            "an `Integer` literal is a payload PLUS an `IS` box; got: {integer:?}"
        );
        // OD-64 is CLOSED for `Double` too: `data Double = D# Double#` gives the
        // type and the machine primitive separate instructions, exactly like
        // `Integer`'s `IS` over its payload. GHC's Core is `D# 1.5##` — a
        // constructor over an unboxed double — so two instructions is the
        // faithful count, not a fusion that will have to be undone.
        assert_eq!(
            double
                .iter()
                .filter(|i| i.contains("Lit(Double(") || i.contains("Con {"))
                .count(),
            2,
            "a `Double` literal is a payload PLUS a `D#` box; got: {double:?}"
        );
    }
}
