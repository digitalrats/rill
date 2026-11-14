//! Dictionary **planning**: which `(class, type)` pairs a program needs, in
//! which order, and how each method slot is provided.
//!
//! Lowering collects the pairs the program mentions
//! ([`TypedProgram::dict_selections`](crate::types::infer::TypedProgram::dict_selections)),
//! and this module turns them into an ordered plan. Lowering then compiles the
//! one code fragment each [`SlotKind::Body`] slot needs and emits the IR's
//! descriptor list ([`DictDesc`](crate::ir::DictDesc)), which
//! [`WorldState::seat`](crate::program::WorldState::seat) materialises into
//! [`Value::Dictionary`](crate::arena::Value::Dictionary) values.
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

use crate::arena::KernelId;
use crate::error::{CompileError, Span};
use crate::ir::DictGap;
use crate::kernels;
use crate::types::ty::{InstanceInfo, ModuleId, TypeEnv, ValueTy};

/// How one method slot of a planned dictionary is provided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotKind {
    /// The instance is primitive and a compiler kernel implements the method.
    /// Chosen by [`kernels::kernel_for_method`] — the ONE `(class, method)`
    /// table, which lowering's primitive-call path also consults.
    Kernel(KernelId),
    /// A source body: the instance's equation, or the class default when the
    /// instance omits the method. Lowering compiles it into one fragment.
    Body,
}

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
    /// Whether `ty_key` names a buffer type. A kernel's availability can depend
    /// on the operand kind (see [`kernels::has_instruction`]), so the kind
    /// travels with the plan instead of being re-derived from a spelling.
    pub(crate) is_buffer: bool,
    /// The class's DIRECT superclasses as `(class, id)` pairs, in the order
    /// the class declares them. Each is planned earlier than this pair, so its
    /// descriptor index is already known when this one is materialised.
    pub(crate) supers: Vec<(String, String)>,
    /// The INSTANCE CONTEXT as `(class, id)` pairs: the dictionaries this
    /// one is a FUNCTION of, planned earlier for the same reason.
    ///
    /// `instance (Show a, Show b) => Show (Tuple2 a b)` mentioned at
    /// `Tuple2 Int Int` yields `Show Int` twice (deduplicated by the plan's
    /// `seen` set), and its `show` forwards to those slots.
    pub(crate) params: Vec<(String, String)>,
    /// The class's declared type variable, needed to type a body's parameters.
    pub(crate) class_var: String,
    /// Method names in the class's declaration order, parallel to
    /// [`Self::slots`].
    pub(crate) method_names: Vec<String>,
    /// How each method is provided, parallel to [`Self::method_names`].
    pub(crate) slots: Vec<SlotKind>,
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
/// registered under it (`Pair Int Int`, `FixedBuffer Double`), otherwise the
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
    crate::types::ty::value_type_key(env, ty).unwrap_or_else(|| format!("{ty:?}"))
}

/// Plan every dictionary the program needs from the pairs it mentions.
///
/// `mentioned` is the evidence
/// [`dict_selections`](crate::types::infer::TypedProgram::dict_selections)
/// recorded: `(class, concrete type)` for a call site, or `(class,
/// ValueTy::Dict(g))` under a given constraint. Many call sites, one dictionary
/// — duplicate pairs collapse to a single descriptor.
pub(crate) fn plan(
    env: &TypeEnv,
    from: ModuleId,
    mentioned: &[(String, ValueTy)],
) -> Result<Plan, CompileError> {
    // A deterministic starting order: the evidence arrives from a hash map, so
    // its iteration order cannot decide the IR's dictionary layout.
    let mut seeds: Vec<(String, ValueTy)> = mentioned.to_vec();
    seeds.sort_by_key(|(class, ty)| format!("{class}\u{1}{ty:?}"));
    seeds.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);

    let mut plan = Plan::default();
    let mut dfs = Dfs::default();
    for (class, ty) in &seeds {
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
        // THE INSTANCE CONTEXT: which dictionaries this one is a function of.
        //
        // `instance (Show a, Show b) => Show (Tuple2 a b)` used at
        // `Tuple2 Int Int` needs `Show Int` twice. The constraint names the
        // instance's PARAMETER (`Show a`), and the parameter's value comes from
        // the type this dictionary describes: `head_args` names the parameters
        // in the same order the head applies them.
        let mut params: Vec<(String, String)> = Vec::new();
        if !info.constraints.is_empty() {
            let bound: HashMap<String, ValueTy> = info
                .head_args
                .iter()
                .zip(type_arguments(ty))
                .map(|(name, arg)| (name.clone(), arg))
                .collect();
            let mut missing_param: Option<String> = None;
            for (cclass, cvar) in &info.constraints {
                let Some(cty) = bound.get(cvar) else {
                    missing_param = Some(format!("{cclass} {cvar}"));
                    break;
                };
                let pid = type_id(env, cty);
                if index.contains_key(&(cclass.clone(), pid.clone())) {
                    params.push((cclass.clone(), pid));
                } else {
                    missing_param = Some(format!("{cclass} {cvar}"));
                    break;
                }
            }
            if let Some(missing) = missing_param {
                plan.gaps.push(DictGap {
                    class: class.clone(),
                    ty_key: Some(ty_key),
                    reason: format!(
                        "the instance context requires `{missing}`, whose dictionary is not \
                         in this build"
                    ),
                });
                continue;
            }
        }
        let method_names: Vec<String> = class_info.methods.iter().map(|(m, _)| m.clone()).collect();
        let slots: Vec<SlotKind> = method_names
            .iter()
            .map(|m| slot_kind(class, m, &info))
            .collect();
        index.insert((class.clone(), id.clone()), plan.dicts.len());
        plan.dicts.push(DictPlan {
            class: class.clone(),
            ty: ty.clone(),
            is_buffer: env.instance_key_is_buffer(&ty_key),
            ty_key,
            id,
            supers,
            params,
            class_var: class_info.var.clone(),
            class_arity: class_info.arity,
            method_names,
            slots,
        });
    }
    Ok(plan)
}

/// The type arguments a dictionary's type applies its constructor to.
///
/// `Tuple2 Int Int` yields `[Int, Int]`, which is what an instance's
/// `head_args` names positionally. A type that applies no constructor (a bare
/// `Int`) yields nothing.
fn type_arguments(ty: &ValueTy) -> Vec<ValueTy> {
    match ty {
        ValueTy::Con(_, args) | ValueTy::TyConApp(_, args) => args.clone(),
        _ => Vec::new(),
    }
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
    // The dictionary's identity is the FULL type, not the registry key: a
    // derived instance is registry-keyed by its head name, so two instantiations
    // of it share a key and would otherwise look like the same dictionary.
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
                .filter(|(method, _)| {
                    slot_kind(class, method, info) == SlotKind::Body
                        && body_of(env, from, class, ty_key, method).is_none()
                })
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
/// [`SlotKind::Body`] and are compiled like any other equation. This is the same
/// decision lowering's primitive-call path makes, from the same table.
fn slot_kind(class: &str, method: &str, info: &InstanceInfo) -> SlotKind {
    if info.primitive {
        if let Some(kernel) = kernels::kernel_for_method(class, method) {
            return SlotKind::Kernel(kernel);
        }
    }
    SlotKind::Body
}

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
    if let Some(found) = env
        .instance_of(class, ty_key, from)
        .and_then(|i| i.methods.get(method))
        .cloned()
    {
        return Some(found);
    }
    env.class_of(class, from)
        .and_then(|c| c.defaults.get(method).cloned())
}
