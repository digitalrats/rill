//! Dictionary **planning**: which `(class, type)` pairs a program needs, in
//! which order, and how each method slot is provided.
//!
//! Lowering collects the pairs the program mentions
//! ([`TypedModule::dict_selections`](crate::types::infer::TypedModule::dict_selections)),
//! and this module turns them into an ordered plan. Lowering then compiles the
//! one code fragment each method slot needs and emits the IR's descriptor list
//! ([`DictDesc`](crate::ir::DictDesc)), which
//! [`WorldState::seat`](crate::program::WorldState::seat) materialises into
//! method bodies, compiled once.
//!
//! Three rules make the result usable by seat in one forward pass:
//!
//! 1. **Transitive closure.** A dictionary's superclasses are themselves
//!    planned, so a *mentioned* `Num a` also yields `Eq a` and `Ord a` (System
//!    FC: the subclass dictionary holds the superclass ones). Every superclass
//!    describes the SAME type — the class variable is shared across the chain.
//! 2. **Topological order.** A superclass pair is planned before every pair
//!    that references it, so a `supers` index always names an already-built
//!    slot.
//! 3. **No silent truncation.** A superclass cycle is a hard error naming the
//!    cycle. A pair that cannot be expressed yet becomes a
//!    [`DictGap`](crate::ir::DictGap) carrying the reason, and no dictionary is
//!    built for it *or* for a pair that depends on it.
//!
//! `ty_key` always comes from [`instance_key`], the registry's own identity
//! (the full [`value_type_key`](crate::types::ty::value_type_key) when an
//! instance is registered under it, else the head name a partial or derived
//! instance is keyed by). A dictionary and its instance therefore cannot
//! disagree about which type they describe.

use std::collections::HashMap;

use crate::error::{CompileError, Span};
use crate::ir::DictGap;
use crate::types::ty::{InstanceInfo, ModuleId, TypeEnv, ValueTy};

/// One dictionary to build, with every slot already classified.
#[derive(Debug, Clone)]
pub(crate) struct DictPlan {
    /// The class whose vtable this is.
    pub(crate) class: String,
    /// The concrete type the dictionary describes, and how the class variable
    /// must be substituted when the body is typed.
    pub(crate) ty: ValueTy,
    /// The class's kind arity of the class variable (`0` for `Eq a`, `1` for
    /// `Functor f`).
    ///
    /// It selects the substitution the body is typed under, mirroring
    /// [`method_dispatch_key`](crate::types::infer::method_dispatch_key):
    /// an arity-0 class keys by the solved full type, a constructor class by
    /// the head constructor. The two cannot be mixed — a `Functor IO` body
    /// typed with the evidence's nominal `App("IO", [])` instead of the
    /// registry's `Data("IO", [])` would see a non-record where a field is
    /// projected.
    pub(crate) class_arity: usize,
    /// The instance-registry key of `ty` for `class` (see [`instance_key`]).
    /// It locates the INSTANCE (its equations, its kernel flags); it does not
    /// distinguish two instantiations of one derived instance, which is what
    /// [`Self::id`] is for.
    pub(crate) ty_key: String,
    /// The FULL spelling of `ty` (see [`type_id`]): this plan entry's identity.
    pub(crate) id: String,
    /// The class's DIRECT superclasses as `(class, id)` pairs, in the order
    /// the class declares them. Each is planned earlier than this pair, so its
    /// descriptor index is already known when this one is materialised.
    pub(crate) supers: Vec<(String, String)>,
    pub(crate) class_var: String,
    /// The ELEMENT dictionaries this slot's body may use, as `(class, id)`
    /// pairs — the instance's declared context applied to the type arguments.
    ///
    /// A slot is a dictionary PARAMETER in the GHC sense
    /// (`$fShowList = \r [$dShow] … $dShow …`), so its body has exactly two
    /// dictionaries in scope: the ELEMENT's (this list) and its own
    /// ([`Self::class`] at [`Self::id`]). MEASURED, and the reason it must be
    /// recorded rather than re-derived: `instance Show a => Show [a]`'s default
    /// `showList` body is ONE AST shared by every instantiation, so its
    /// span-keyed evidence holds whichever level inference typed last
    /// (`[[Int]]` at all three levels of `show ([[[1]]])`), and the body then
    /// rendered an `Integer` as if it were a `[Int]`.
    ///
    /// `Show [] ([] Integer)` yields `("Show", "[] Integer")`: the body renders
    /// elements of type `[Integer]`, so `Show [Integer]` is the dictionary it
    /// needs. Empty for a monomorphic instance (`Show Integer`), whose body has
    /// no element dictionary at all.
    ///
    /// The TYPE travels with the key because a polymorphic instance is
    /// registered under its head alone (`[]`), and `dict_for` needs the full
    /// type to pick the right INSTANTIATION of it.
    pub(crate) elements: Vec<(String, String, ValueTy)>,
    /// Method names in the class's declaration order.
    ///
    /// The slot list IS this list: a dictionary has one slot per method, in this
    /// order, and every slot is a compiled body (see `FragmentIr::body` for what
    /// a body may be). There was a `slots: Vec<SlotKind>` beside it, with ONE
    /// variant, compared against itself and then discarded at the single place
    /// that read it — a leftover from distinguishing kernels from source bodies.
    pub(crate) method_names: Vec<String>,
}

/// The planning result: the ordered plan and the pairs that could not be
/// described.
#[derive(Debug, Clone, Default)]
pub(crate) struct Plan {
    /// Dictionaries in topological order.
    pub(crate) dicts: Vec<DictPlan>,
    /// Pairs the program mentions that this stage cannot express.
    pub(crate) gaps: Vec<DictGap>,
}

/// The instance-registry key of `ty` for `class`.
///
/// The registry's own identity, in the registry's own order: the full
/// [`value_type_key`](crate::types::ty::value_type_key) when an instance is
/// registered under it (`Tuple2 Int Int`, `FixedBuffer Double`), otherwise the
/// head name a partial or derived instance is keyed by (`Kleisli`, `ST`).
///
/// When neither exists, the pair has no registry identity at all — an abstract
/// given-constraint witness (`C g`) or a type no instance declares. `None` then,
/// so the caller reports a gap instead of inventing a key.
pub(crate) fn instance_key(
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    ty: &ValueTy,
) -> Option<String> {
    let registered = |key: &str| env.instance_of(class, key, from).is_some();
    let full = crate::types::ty::value_type_key(env, ty);
    if let Some(key) = &full {
        if registered(key) {
            return Some(key.clone());
        }
    }
    if let Some(key) = env.type_name_of_vty(ty) {
        if registered(&key) {
            return Some(key);
        }
    }
    None
}

/// The FULL identity of a type, for ordering and for naming dependencies.
///
/// [`instance_key`] is the REGISTRY's identity and is deliberately coarse: a
/// derived `instance Show (Tuple2 a b)` is registered under the head name
/// `Tuple2`, so `Tuple2 Int Int` and `Tuple2 Int Bool` share it. That is the
/// right key for finding the instance, and the WRONG key for telling two
/// dictionaries apart — measured: `Show ((Int, Int), (Int, Int))` planned a
/// `Show (Tuple2 …)` whose context parameter it then resolved against the
/// `Show (Tuple2 …)` of a DIFFERENT argument type, which the cycle check
/// reported as a loop because both shared the key `Tuple2`.
///
/// This is the type's own spelling (`Tuple2 (Tuple2 Int Int) Int`), so distinct
/// instantiations stay distinct. A type with no registry spelling at all still
/// gets a stable one from its debug form — it is a hash key, never shown to a
/// user, and the value the user sees still comes from [`instance_key`].
pub(crate) fn type_id(env: &TypeEnv, ty: &ValueTy) -> String {
    crate::types::ty::value_type_key(env, ty)
        .unwrap_or_else(|| render_type_in(ty, &|h| env.name_of(*h)))
}

/// A type's identity for dictionary purposes: like `Debug`, but every VARIABLE
/// is the SAME placeholder.
///
/// `ST s a` and `ST s' a` are one type here (the `ST` constructor at two
/// unknowns), while `ST Int a` and `ST Double a` are two. `head_of` renders a
/// constructor, so the identity can use the environment's NAME table.
fn render_type_in(
    ty: &ValueTy,
    head_of: &dyn Fn(&crate::types::symbol::Symbol) -> String,
) -> String {
    match ty {
        // Every variable is ONE placeholder: `Var(1)` and `TyConVar(9)` are the
        // same unknown, and their ids are an artifact of inference order.
        ValueTy::Var(_) | ValueTy::TyConVar(_) => "_".to_string(),
        ValueTy::Con(head, _, args) => {
            if args.is_empty() {
                head_of(head)
            } else {
                let inner: Vec<String> = args.iter().map(|a| render_type_in(a, head_of)).collect();
                format!("{}({})", head_of(head), inner.join(","))
            }
        }
        ValueTy::TyConApp(_f, args) => {
            let inner: Vec<String> = args.iter().map(|a| render_type_in(a, head_of)).collect();
            format!("_({})", inner.join(","))
        }
        ValueTy::Thunk(a, b) => format!(
            "({}->{})",
            render_type_in(a, head_of),
            render_type_in(b, head_of)
        ),
        ValueTy::Forall(p) => {
            let names: Vec<String> = p.vars.iter().map(|(_, n)| n.clone()).collect();
            format!(
                "forall {}. {}",
                names.join(" "),
                render_type_in(&p.body, head_of)
            )
        }
        ValueTy::UnboxedTuple1(a) => format!("(# {} #)", render_type_in(a, head_of)),
        ValueTy::UnboxedTuple2(a, b) => format!(
            "(# {}, {} #)",
            render_type_in(a, head_of),
            render_type_in(b, head_of)
        ),
        ValueTy::UnboxedTuple3(a, b, c) => format!(
            "(# {}, {}, {} #)",
            render_type_in(a, head_of),
            render_type_in(b, head_of),
            render_type_in(c, head_of)
        ),
        other => format!("{other:?}"),
    }
}

/// Plan every dictionary the program needs from the pairs it mentions.
///
/// `mentioned` is the evidence
/// [`dict_selections`](crate::types::infer::TypedModule::dict_selections)
/// recorded: `(class, concrete type)` for a call site, or `(class,
/// ValueTy::Dict(g))` under a given constraint. Many call sites, one dictionary
/// — duplicate pairs collapse to a single descriptor.
pub(crate) fn plan(
    env: &TypeEnv,
    from: ModuleId,
    mentioned: &[(String, ValueTy)],
) -> Result<Plan, CompileError> {
    // NO `seeds` COPY. The closure below is already duplicate-free and
    // order-independent: `visit` inserts `(class, instance identity)` into
    // `dfs.seen` and returns early on a repeat, and the plan is materialised
    // from `dfs.order`, a post-order over that visited set. Sorting and
    // de-duplicating `mentioned` first was a second, WEAKER copy of the same
    // guarantee — weaker because it compared whole `ValueTy`s (including
    // variable ids), the very comparison that produced duplicate descriptors.
    // MEASURED: removing it changes no test's outcome.
    let mut plan = Plan::default();
    let mut dfs = Dfs::default();
    for (class, ty) in mentioned {
        visit(env, from, class, ty, &mut dfs, &mut plan.gaps, false)?;
    }
    let order = dfs.order;

    // Materialise in plan order. A pair whose superclass produced no
    // descriptor cannot be built either: a dictionary must never hold a
    // dangling superclass ref.
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for (class, ty) in &order {
        let Some(ty_key) = instance_key(env, from, class, ty) else {
            continue;
        };
        let Some(info) = env.instance_of(class, ty_key.as_str(), from).cloned() else {
            continue;
        };
        let Some(class_info) = env.class_of(class, from) else {
            continue;
        };
        if let Some(reason) = unbuildable_reason(env, from, class, &ty_key, &info) {
            plan.gaps.push(DictGap {
                class: class.clone(),
                ty_key: Some(ty_key),
                reason,
            });
            continue;
        }
        // Every superclass dictionary must already be planned; the plan order
        // guarantees that when nothing was dropped. A superclass shares the
        // class variable, so its dictionary describes the SAME type — and the
        // same identity — as this one.
        let id = type_id(env, ty);
        let mut supers = Vec::with_capacity(class_info.superclasses.len());
        let mut missing_super = None;
        for (sup, _var) in &class_info.superclasses {
            if index.contains_key(&(sup.clone(), id.clone())) {
                supers.push((sup.clone(), id.clone()));
            } else {
                missing_super = Some(sup.clone());
                break;
            }
        }
        if let Some(sup) = missing_super {
            plan.gaps.push(DictGap {
                class: class.clone(),
                ty_key: Some(ty_key),
                reason: format!(
                    "superclass `{sup}` has no dictionary for this type in this build \
                     (design §3.10: a dictionary that is a function of another \
                     dictionary is not expressible yet)"
                ),
            });
            continue;
        }
        let method_names: Vec<String> = class_info.methods.iter().map(|(m, _)| m.clone()).collect();
        // THE ELEMENT DICTIONARIES, resolved from the instance's own context.
        //
        // `instance Show a => Show [a]` declares `(Show, "a")`, and `ty` supplies
        // the value of `a` positionally (`[] ([] Integer)` → `a := [Integer]`), so
        // the body's element dictionary is `Show [] Integer`. A context variable
        // the type does not bind (a monomorphic instance) contributes nothing.
        let elements: Vec<(String, String, ValueTy)> = {
            let head_args = info.head_args.clone();
            let args = type_arguments(&ty);
            let bound: HashMap<&str, &ValueTy> = head_args
                .iter()
                .map(|s| s.as_str())
                .zip(args.iter())
                .collect();
            info.constraints
                .iter()
                .filter_map(|(cclass, cvar)| {
                    let t = bound.get(cvar.as_str())?;
                    let key = instance_key(env, from, cclass, t)?;
                    Some((cclass.clone(), key, (*t).clone()))
                })
                .collect()
        };
        index.insert((class.clone(), id.clone()), plan.dicts.len());
        plan.dicts.push(DictPlan {
            class: class.clone(),
            ty: ty.clone(),
            ty_key,
            id,
            supers,
            elements,
            class_var: class_info.var.clone(),
            class_arity: class_info.arity,
            method_names,
        });
    }
    Ok(plan)
}

/// The type arguments a dictionary's type applies its constructor to.
///
/// `Tuple2 Int Int` yields `[Int, Int]`, which is what an instance's
/// `head_args` names positionally. A type that applies no constructor (a bare
/// `Int`) yields nothing.
pub(crate) fn type_arguments(ty: &ValueTy) -> Vec<ValueTy> {
    match ty {
        ValueTy::Con(_, _, args) | ValueTy::TyConApp(_, args) => args.clone(),
        // A polytype's body arguments are not instance-head arguments.
        ValueTy::Forall(_) => Vec::new(),
        ValueTy::UnboxedTuple1(_)
        | ValueTy::UnboxedTuple2(_, _)
        | ValueTy::UnboxedTuple3(_, _, _) => Vec::new(),
        _ => Vec::new(),
    }
}

/// The `(class, variable)` context an instance DECLARES, read through ownership
/// (§5.5.2): `instance (Ix i, Eq e) => Eq (Array i e)` yields `[("Ix","i"),
/// ("Eq","e")]`.
///
/// A slot compiles a body in ITS OWN instance's context, so this is what tells
/// lowering which given constraints that body may discharge — and, together with
/// the dictionary's concrete type, what each variable became.
pub(crate) fn instance_context_of(
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    ty_key: &str,
) -> Vec<(String, String)> {
    env.instance_of(class, ty_key, from)
        .map(|i| i.constraints.clone())
        .unwrap_or_default()
}

/// The state of the depth-first walk over the dictionary closure.
///
/// It is a struct rather than four parameters so the recursive call reads as
/// "this pair, from this kind of edge" — the walk's OWN state is not part of a
/// call's identity and should not compete with it in the signature.
#[derive(Default)]
struct Dfs {
    /// Dictionaries in topological order: every dependency precedes its user.
    order: Vec<(String, ValueTy)>,
    /// The dictionary identities already planned, so two spellings of one type
    /// (`App` vs `Data` flavour) still yield exactly ONE dictionary, and two
    /// INSTANTIATIONS of one derived instance (`Tuple2 Int Int` vs `Tuple2 Int
    /// Bool`, both registry-keyed `Tuple2`) stay TWO.
    seen: std::collections::HashSet<(String, String)>,
    /// The DFS stack, for cycle detection.
    visiting: Vec<Visited>,
}

/// One frame of the visiting stack: the dictionary being planned and the KIND
/// of edge that reached it, so a cycle can be attributed to the declaration that
/// caused it.
struct Visited {
    class: String,
    /// The dictionary's full identity (see [`type_id`]).
    id: String,
    /// Whether the edge that reached this dictionary was a SUPERCLASS edge
    /// (rather than an instance-context edge).
    via_superclass: bool,
}

/// Depth-first visit of one `(class, type)` pair: plan its superclasses first,
/// then itself.
///
/// `visiting` is the DFS stack of `(class, type-key)` pairs, so re-entering one
/// means the dictionary closure loops. That is a hard error naming the loop — the
/// design forbids a silent truncation, and a truncated table would leave a
/// dictionary without its superclass.
///
/// The pair — not the class name alone — is the unit: `Show (Tuple2 a b)` needs
/// `Show a`, which is the SAME class at a DIFFERENT type. Keying the stack on the
/// class name alone made that legal nesting look like a superclass cycle.
fn visit(
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    ty: &ValueTy,
    dfs: &mut Dfs,
    gaps: &mut Vec<DictGap>,
    // Whether the edge that reached THIS pair was a superclass edge.
    via_superclass: bool,
) -> Result<(), CompileError> {
    // THE IDENTITY IS THE INSTANCE'S, NOT THE TYPE'S `Debug` RENDERING.
    //
    // A dictionary answers "which instance does this type satisfy", so two types
    // that select the SAME instance are ONE dictionary. For a type-constructor
    // instance the registry key discards the arguments (`Monad (ST s)` keys as
    // `ST`), and a required instance is unique per key (Haskell 2010 §4.3.2), so
    // the key IS the identity.
    //
    // MEASURED, and it is why this is not `type_id`: `type_id` falls back to
    // `format!("{ty:?}")` whenever `value_type_key` answers `None` (which it does
    // for EVERY variable), so `ST Var(1) a` and `ST TyConVar(9) a` produced two
    // DIFFERENT ids — `Con(#15, [Var(1), …])` vs `Con(#15, [TyConVar(9), …])` —
    // so `dfs.seen` treated them as two pairs while `instance_key` gave both
    // `"ST"`, and the SAME tower was built TWICE (measured: one program produced
    // `Functor, Applicative, Monad` twice over, with identical `ty_key`s).
    //
    // `type_id` remains for the cases with no registry identity at all — a
    // `Con`-headed type nothing declares — where the key cannot be computed.
    // THE IDENTITY IS THE FULL TYPE, with every VARIABLE rendered as one
    // placeholder.
    //
    // Two requirements, both measured, and they point in opposite directions:
    //
    //  * `Tuple2 Int Int` and `Tuple2 (Tuple2 Int Int) Int` share the registry
    //    key `Tuple2`, yet they are DIFFERENT dictionaries — their instance
    //    contexts differ (`Show Int` vs `Show (Tuple2 Int Int)`). Collapsing
    //    them made one body read another's context (test
    //    `two_instantiations_of_one_instance_are_two_dictionaries`). So the
    //    identity must keep the ARGUMENTS.
    //
    //  * `ST Var(1) a` and `ST TyConVar(9) a` select ONE dictionary, because the
    //    instance is `Monad (ST s)` — the region is not part of the key. `Debug`
    //    printing made them two ids and built the whole tower twice (measured).
    //
    // The difference between the rows is not "how many arguments", it is WHAT
    // the arguments are: concrete types must distinguish dictionaries, while
    // VARIABLES are not part of the type's identity at all — two variables are
    // the same unknown. So variables render as one placeholder and everything
    // else renders as itself.
    let id = type_id(env, ty);
    // The cycle check comes FIRST: an already-planned pair short-circuits, but a
    // pair that is still on the DFS stack means the closure loops.
    if let Some(start) = dfs
        .visiting
        .iter()
        .position(|v| v.class == class && v.id == id)
    {
        let mut cycle: Vec<String> = dfs.visiting[start..]
            .iter()
            .map(|v| format!("{} {}", v.class, v.id))
            .collect();
        cycle.push(format!("{class} {id}"));
        // NAME THE EDGE KIND. A loop over `typeclass (B a) => A a` and a loop
        // through instance contexts are different defects with different fixes,
        // and the diagnostic has to say which one the user wrote.
        //
        // The frame at `start` is reached by an edge OUTSIDE the cycle (the seed
        // has none at all), so the check covers the frames AFTER it plus the
        // closing edge being taken right now.
        let via_superclasses =
            via_superclass && dfs.visiting[start + 1..].iter().all(|v| v.via_superclass);
        let kind = if via_superclasses {
            "superclass cycle in dictionary closure"
        } else {
            "cycle in dictionary closure"
        };
        return Err(CompileError::Type {
            msg: format!("{kind}: {}", cycle.join(" -> ")),
            span: Span::new(0, 0),
        });
    }
    if !dfs.seen.insert((class.to_string(), id.clone())) {
        return Ok(());
    }
    let key = instance_key(env, from, class, ty);
    let Some(ty_key) = key else {
        // No registry identity: an abstract given-constraint witness (`C g`) or
        // a type no instance declares. It cannot be ordered or built, and the
        // reason has to be visible.
        gaps.push(DictGap {
            class: class.to_string(),
            ty_key: crate::types::ty::value_type_key(env, ty),
            reason: match ty {
                ValueTy::Dict(given) => format!(
                    "abstract witness of the given constraint `{}`: the dictionary \
                     arrives as a parameter (design §3.7 step 3), not from this table",
                    env.names.name_of(*given)
                ),
                other => format!("no instance of `{class}` is registered for `{other:?}`"),
            },
        });
        return Ok(());
    };
    // Through OWNERSHIP: the instance has to be reachable from this module
    // (§5.5.2), which is the same answer `instance_key` just gave.
    let Some(info) = env.instance_of(class, ty_key.as_str(), from).cloned() else {
        return Ok(());
    };
    // A pair that cannot be built is still ORDERED, so its dependents are
    // rejected with a reason instead of silently getting an incomplete table.
    let unbuildable = unbuildable_reason(env, from, class, &ty_key, &info);
    dfs.visiting.push(Visited {
        class: class.to_string(),
        id,
        via_superclass,
    });
    if unbuildable.is_none() {
        for (sup, _var) in env
            .class_of(class, from)
            .map(|c| c.superclasses.clone())
            .unwrap_or_default()
        {
            // A superclass constraint shares the class variable, so it
            // describes the SAME type as the subclass dictionary.
            visit(env, from, &sup, ty, dfs, gaps, true)?;
        }
        // THE INSTANCE CONTEXT is a dependency too, and it comes FIRST for the
        // same reason superclasses do: the materialise pass reads its
        // dictionaries out of `index`, and a forward reference there has no
        // descriptor to name. Measured: `Show (Tuple2 Int Int)` was ordered
        // BEFORE its own `Show Int` parameter, so `params` could not be
        // resolved and the dictionary was dropped while `order` still listed
        // it — the plan built `Show Int` alone.
        //
        // The constraint names the instance's PARAMETER (`Show a`), and the
        // parameter's value is the corresponding argument of the type this
        // dictionary describes.
        let bound: std::collections::HashMap<&str, ValueTy> = info
            .head_args
            .iter()
            .zip(type_arguments(ty))
            .map(|(name, arg)| (name.as_str(), arg))
            .collect();
        for (cclass, cvar) in &info.constraints {
            if let Some(cty) = bound.get(cvar.as_str()) {
                visit(env, from, cclass, cty, dfs, gaps, false)?;
            }
        }
    }
    dfs.visiting.pop();
    // The gap itself is recorded when the pair is materialised, so a pair that
    // is both unbuildable AND a broken dependent reports one reason, not two.
    dfs.order.push((class.to_string(), ty.clone()));
    Ok(())
}

/// Why the pair has no descriptor, or `None` when it can be built.
///
/// Every clause is a real limitation of a flat vtable, and each one becomes the
/// verbatim [`DictGap::reason`] so the report never claims more than is true.
fn unbuildable_reason(
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    ty_key: &str,
    info: &InstanceInfo,
) -> Option<String> {
    // A constraint-parameterised instance used to be refused here: its
    // dictionary is a function of other dictionaries, and the flat vtable had
    // no field for them. `DictDesc::params` is that field now, and `plan`
    // schedules the parameter dictionaries before this one, so the instance is
    // expressible and must NOT be reported as a gap.
    let missing: Vec<String> = env
        .class_of(class, from)
        .map(|c| {
            c.methods
                .iter()
                .filter(|(method, _)| body_of(env, from, class, ty_key, method).is_none())
                .map(|(method, _)| method.clone())
                .collect()
        })
        .unwrap_or_default();
    if !missing.is_empty() {
        return Some(format!(
            "the instance provides no body and the class declares no default for method(s) {}",
            missing.join(", ")
        ));
    }
    None
}

/// How `method` is provided for a resolved instance.
///
/// A primitive instance's methods are compiler kernels — but only where
/// [`kernels::kernel_for_method`] names one. `Ord`'s `min`/`max` are ordinary
/// default bodies even on a primitive instance, so they fall through to
/// The source body that provides `method` for the pair, if any: the instance's
/// own equation first, then the class default (the same precedence
/// `instantiate_method` applies).
pub(crate) fn body_of(
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    ty_key: &str,
    method: &str,
) -> Option<(Vec<String>, crate::ast::Expr)> {
    body_of_owned(env, from, class, ty_key, method).map(|(p, b, _)| (p, b))
}

/// [`body_of`] WITH the module that DECLARES the body it returned.
///
/// The owner is not decoration: a method body is written in ONE module and is
/// inlined wherever the dictionary is built, so its free names belong to that
/// module's scope, never the caller's (§5.5.2). MEASURED, and the reason this
/// exists: `Show Double`'s body is `__show_double x`, the body's owner is
/// `prelude`, and `__show_double` is declared by `Compiler` — a module `Main`
/// imports only through `prelude`. Without the owner, lowering the slot reported
/// "unknown collection op `__show_double`".
///
/// A CLASS DEFAULT belongs to the module that declares the CLASS, which is where
/// its text was written.
pub(crate) fn body_of_owned(
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    ty_key: &str,
    method: &str,
) -> Option<(Vec<String>, crate::ast::Expr, ModuleId)> {
    // An INSTANCE body: the owner is the instance's declaring module.
    let owner = env
        .instance_sources(class, ty_key, from)
        .into_iter()
        .find(|(_, info)| info.methods.contains_key(method))
        .map(|(m, _)| m);
    if let Some(found) = env
        .instance_of(class, ty_key, from)
        .and_then(|i| i.methods.get(method))
        .cloned()
    {
        return Some((found.0, found.1, owner.unwrap_or(from)));
    }
    // A CLASS DEFAULT: the class's own module wrote the default body.
    let (c, class_owner) = env.class_owner_of(class)?;
    let (p, b) = c.defaults.get(method)?.clone();
    Some((p, b, class_owner))
}
