//! Arrow type model: a program is a transform over value types (linear lambda
//! model — all data is equal; there is no signal/value split).
//!
//! An expression's type is a single [`ValueTy`] wrapped in [`Ty`]; channel
//! arity is gone (`ins`/`outs` vectors were removed with the block track). A
//! signal is an ordinary constructor application — `FixedBuffer elem`, exactly
//! like `Maybe a` — executed as `Value::Buffer` on the value track. [`ArrowTy`]
//! is a back-compat alias for [`Ty`]; [`Block`] a back-compat alias for
//! [`ValueTy`].

use std::collections::{HashMap, HashSet};

use crate::ast::{Decl, Expr, TypeExpr};
use crate::error::{CompileError, Span};
use crate::mode::Mode;
use crate::types::symbol::Symbol;

use super::unify::unify_value;

/// A unification variable identifier.
pub type TypeVarId = u32;

/// Upper bound on `resolve_value` chain-following depth. Legitimate nesting —
/// function types (`Func([Func([...])], ...)`) and the argument lists of
/// `App`/`Data`/`Newtype` applications — stays well below this; a value type
/// deeper than this is either a cyclic binding or a pathological program, and
/// resolving it must degrade to the unresolved var — never a stack overflow.
/// The occurs-check in `unify_value` rejects cycles at the source.
pub(crate) const MAX_VALUE_RESOLVE_DEPTH: usize = 64;

/// Type of an arena value. All data is equal — there is no signal/value split
/// (linear lambda model); a signal buffer is the ordinary constructor
/// application `FixedBuffer elem`, built by [`ValueTy::buffer_ty`].
#[derive(Debug, Clone, PartialEq)]
pub enum ValueTy {
    // `Int` and `Double` are NOT leaves. Each is a LIFTED type declared in the
    // PRELUDE (`data Int = I# Int#`, `data Double = D# Double#`), so each is
    // `Con("Int", [])` / `Con("Double", [])` — the ordinary constructor
    // application every other data type uses.
    //
    // The variants that used to stand here gave one concept TWO representations,
    // and the cost was paid in exactly the currency this file's neighbours
    // describe: `unify` carried arms whose only job was to equate the two
    // spellings, `is_int_ty`/`is_double_ty` existed so a consumer could ask the
    // question twice, and the spellings still drifted — measured, `show (7 ::
    // Int)` faulted at run time because the operand arrived as `Con("Int", [])`
    // while the kernel forced a leaf.
    //
    // UNLIFTED is a different fact and keeps its own representation:
    // `Prim("Int#")` / `Prim("Double#")`, because unlifted-ness is a property of
    // the type that unification must see (GHC 9.10.3: `:kind Int#` is
    // `TYPE IntRep`, while `[Int#]` is `Expected a lifted type`). Removing the
    // leaves sharpens that distinction rather than blurring it: `Con("Int")` is
    // lifted, `Prim("Int#")` is not, and they never unify.
    //
    // `Integer` was the same case and was removed first (`774ebed`).
    // `String` is NOT a leaf either: Haskell 2010 §6.1.2 makes it a SYNONYM,
    // `type String = [Char]`, so its value type is the list application
    // `Con("[]", [Con("Char", [])])` like any other synonym target. A leaf here
    // was a second representation of a type the registry already spells.
    // `()` is NOT a leaf either: it is `data Unit = ()` — an ordinary declared
    // sum type with one nullary constructor (Haskell 2010 §3.9), so it is
    // `Con("()", [])` like any other declared type, and `Show`/`Eq` are
    // instances written in the Prelude.
    /// A TYPE CONSTRUCTOR applied to its type arguments — GHC's `TyConApp
    /// TyCon [Type]`: `List Double`, `Tuple2 Int Int`, `Maybe a`, `Bool`, `IO a`.
    ///
    /// There is exactly ONE representation for "a constructor applied to
    /// arguments", whether the constructor is a declared `data`/abstract type or
    /// a builtin. Whether a name denotes an algebraic data type is a question
    /// asked of the [`TypeEnv::is_declared_data`] query, never of a second type
    /// shape.
    ///
    /// The OWNER is the module that DECLARED the type constructor, and it is
    /// part of the type's identity: `intern("Tuple2")` is ONE symbol for
    /// `RLC.base`'s builtin tuple and for a user's `data Tuple2`, so the
    /// symbol alone cannot tell the two entities apart (Haskell 2010 §5.5.2
    /// gives an entity the identity `<module>.<name>`). `PartialEq`,
    /// unification, instance-registry keys and type-name checks all compare
    /// `(owner, symbol)`, exactly as [`crate::ast::Expr::Ref`] records the
    /// module its text came from.
    ///
    /// `ModuleId::default()` (0) is an UNOWNED type built by a test or a
    /// compiler-internal template with no declaration behind it; it never
    /// matches a real declaring module.
    Con(Symbol, ModuleId, Vec<ValueTy>),
    // A `newtype` is NOT a second shape here. GHC 9.10.3 measures it as a
    // SPECIAL CASE OF `data`, not an entity of its own: the Core of
    // `newtype N = N Int` is `mk = \ds -> ds \`cast\`` (a coercion, no
    // constructor) and the machine code is `jmp`, while `data D = D Int`
    // allocates. So a newtype application is the SAME `Con` a data application
    // is, and whether a name is a newtype is a question for the registry
    // ([`TypeEnv::newtypes`]) — never a second type shape that every consumer
    // would have to remember to match.
    /// A FUNCTION TYPE, exactly GHC's `* -> *`: one argument type and one
    /// result type. `Thunk(a, r)` is `a -> r`.
    ///
    /// Multi-argument functions are NESTS of unary arrows, because Haskell 2010
    /// §4.3.3 makes application curried: `\x -> \y -> r` is
    /// `Thunk(a, Thunk(b, r))`. There is deliberately no flat `Thunk([a, b], r)`
    /// form — one type, one spelling.
    ///
    /// Measured basis (GHC 9.10.3): `:kind (->)` is `* -> * -> *` and
    /// `:kind (Int# -> Int#)` is `*`, so an arrow is unary whatever its parts
    /// are. A CONSTANT is not an arrow at all (it is just its value type), and
    /// "not known yet" is [`ValueTy::Var`] — so neither the nullary
    /// `Thunk([], [t])` nor the empty `Thunk([], [])` has a meaning here.
    Thunk(Box<ValueTy>, Box<ValueTy>),
    /// Unresolved value-type unification variable.
    Var(TypeVarId),
    /// Type-constructor variable (kind `* -> *` or higher), bound by a
    /// typeclass class variable.
    TyConVar(TypeVarId),
    /// Application of a type-constructor *variable* to arguments: `m b` in a
    /// data-field type (`data K m a b = K { f: a -> m b }`). The head is the id of
    /// the data-type's type parameter (same id space as `Var`/`TyConVar`); when it
    /// resolves to a concrete constructor the application becomes `App(c, args)`.
    TyConApp(TypeVarId, Vec<ValueTy>),
    /// An UNBOXED primitive type — `Int#`, `Double#`, `ByteArray#` — i.e. a
    /// value that lives in a machine register or a raw byte container and has
    /// NO lifted representation.
    ///
    /// This is a separate variant, not `Con("Int#", [])`, because unlifted-ness
    /// is a property of the TYPE that unification must see on its own. Measured
    /// on GHC 9.10.3, the rule is exactly "a type variable (and every type
    /// constructor's parameter) is lifted; an unlifted type cannot bind it":
    ///
    /// * `:kind Int#` → `TYPE IntRep`, `:kind Int` → `*`;
    /// * `[Int#]`, `Maybe Double#`, `D Int#` (`data D t = D t`) → `Expected a
    ///   lifted type, but 'Int#' is an IntRep type`;
    /// * `c (42# :: Int#)` with `c :: a -> a` → `Couldn't match a lifted type
    ///   with an unlifted type`;
    /// * but `data B = B Int#`, `f :: Int# -> Int#` and `[Int# -> Int#]` are
    ///   all ACCEPTED — a field/signature states the type explicitly, and the
    ///   arrow itself is lifted (`:kind (Int# -> Int#)` → `*`).
    ///
    /// A `Con` arm would make `List Int#` indistinguishable from `List Int` for
    /// every consumer that only compares heads, which is exactly the defect this
    /// variant removes.
    Prim(Symbol),
    /// The BOTTOM type: an expression that has NO value — it latches a fault
    /// or diverges, and never returns. GHC's `forall a. a` (Core's
    /// `TyConApp Any`).
    ///
    /// This is a VARIANT, not `Var`: `Var` is "not resolved yet", which is a
    /// position in a unification still to be settled, while `Bottom` is a
    /// settled answer with no type variable at all. Encoding one as the other
    /// is the conflation this crate's `ValueTy` comments refuse everywhere else.
    ///
    /// It unifies with EVERYTHING (a bottoming expression may be used at any
    /// type) but binding it never propagates the other side's structure in.
    Bottom,
    /// The type of a DICTIONARY parameter: the runtime witness a constrained
    /// function takes for one of its class constraints (`f :: Num a => a -> a`
    /// carries one `Dict` for `Num a`).
    ///
    /// The payload is the CLASS NAME. That is the dictionary's identity for
    /// unification, and it lives in the COMPILER only: the runtime dictionary
    /// is a positional vtable with no names (design §3.1), so the class name is
    /// never looked up or compared at run time — it is the static evidence a
    /// `Dict` type exists to make explicit. Two `Dict`s unify exactly when
    /// their class names are equal; a `Dict` never unifies with a data type.
    Dict(Symbol),
    /// A POLYMORPHIC TYPE — GHC's `forall a b. C a => T`, appearing INSIDE a
    /// type (argument or result position, an annotation, a direct data/newtype
    /// field, a synonym target). Outer signature quantification stays on
    /// [`Scheme::vars`] and [`Scheme::constraints`]; this variant is the
    /// nested forall that survives into the value type.
    ///
    /// Boxed so a `ValueTy` slot does not widen by the polytype's fields.
    Forall(Box<PolyTy>),
    /// An UNBOXED 1-tuple — GHC's `(# a #)`, the result shape of
    /// `indexArray#`. Unlifted, not bindable by a type variable, not
    /// comparable. Built only by compiler-owned modules (the hidden `#`
    /// primitives); no source text can spell it.
    UnboxedTuple1(Box<ValueTy>),
    /// An UNBOXED 2-tuple — GHC's `(# a, b #)`, the result shape of
    /// `newArray#`/`readArray#`/`unsafeFreezeArray#`/`unsafeThawArray#`.
    UnboxedTuple2(Box<ValueTy>, Box<ValueTy>),
    /// An UNBOXED 3-tuple — GHC's `(# a, b, c #)`.
    UnboxedTuple3(Box<ValueTy>, Box<ValueTy>, Box<ValueTy>),
}

/// One nested `forall` polytype: bound variables, the class constraints over
/// them (and any outer binder they name), and the body.
///
/// `vars` is ordered so a constraint on an outer binder is listed after that
/// binder (dependency order: `forall a b. Eq a => ...`). `constraints` names
/// class and type-variable ids that are bound by this polytype or by an
/// enclosing binder/scheme.
#[derive(Debug, Clone, PartialEq)]
pub struct PolyTy {
    /// Bound variables, with their source names for diagnostics.
    pub vars: Vec<(TypeVarId, String)>,
    /// Class constraints of this forall, as `(class, type variable)`.
    pub constraints: Vec<(String, TypeVarId)>,
    /// The body the bound variables scope over.
    pub body: ValueTy,
}

/// Whether `v` is the `Integer` type (`Con("Integer", [])`).
///
/// `Integer` is a DECLARED sum type now, so every site that used to ask "is this
/// the Integer leaf" asks this instead. ONE helper, so a later change to the
/// declaration cannot miss a site.

/// Whether a VALUE type admits a structural `Eq`/`Ord`.
///
/// A function type does not: Haskell 2010 defines no `Eq (a -> b)`, and a
/// declaration carrying one is a handle rather than data. Everything else is
/// comparable structurally — a scalar directly, a constructor application when
/// its arguments are, a buffer when its element is.
fn is_comparable_vty(t: &ValueTy) -> bool {
    match t {
        ValueTy::Thunk(..) => false,
        ValueTy::Var(_) | ValueTy::TyConVar(_) => true,
        ValueTy::TyConApp(_, args) => args.iter().all(is_comparable_vty),
        ValueTy::Con(_, _, args) => args.iter().all(is_comparable_vty),
        ValueTy::Dict(_)
        | ValueTy::Forall(_)
        | ValueTy::UnboxedTuple1(_)
        | ValueTy::UnboxedTuple2(_, _)
        | ValueTy::UnboxedTuple3(_, _, _) => false,
        _ => true,
    }
}

/// The DEFAULT type for an ambiguous numeric variable constrained by `classes`,
/// or `None` when no candidate satisfies them all.
///
/// Haskell 2010 §4.3.4 Rule 3: "each defaultable variable is replaced by the
/// first type in the default list that is an instance of all the ambiguous
/// variable's classes". The default list is `default (Integer, Double)` unless
/// the module declares otherwise (there is no `default` declaration in rill
/// yet, so this is the Standard's list).
///
/// The class check is what lowering's dead `Double` fallback omitted. Measured on
/// GHC 9.10.3 (`-ddump-ds`), bare `print (show h)` with
/// `h :: C b => b; h = 1`:
///
/// | constraint        | GHC passes        |
/// |-------------------|-------------------|
/// | `Num b`           | `@Integer`        |
/// | `Integral b`      | `@Integer`        |
/// | `Fractional b`    | `@Double`         |
/// | `(Num b, Fractional b)` | `@Double`   |
/// | (any, with `default ()`) | **an error**, not `Double` |
///
/// So `Integer` is the FIRST candidate and `Double` is reached only when a class
/// excludes `Integer` — which is exactly what checking membership does.
pub fn default_for<'a>(
    env: &TypeEnv,
    classes: impl IntoIterator<Item = &'a str>,
    from: ModuleId,
) -> Option<&'static str> {
    let classes: Vec<&str> = classes.into_iter().collect();
    ["Integer", "Double"]
        .into_iter()
        .find(|cand| match env.vty_of_name_in(cand, from) {
            Some(ty) => classes.iter().all(|c| env.instance_exists(c, &ty, from)),
            None => false,
        })
}

impl ValueTy {
    /// The type of a unary function `arg -> ret`.
    pub fn thunk(arg: ValueTy, ret: ValueTy) -> ValueTy {
        ValueTy::Thunk(Box::new(arg), Box::new(ret))
    }

    /// The two parts of a function type, or `None` when `self` is not one.
    /// ONE accessor, so no consumer pattern-matches the variant's shape.
    pub fn thunk_parts(&self) -> Option<(&ValueTy, &ValueTy)> {
        match self {
            ValueTy::Thunk(a, r) => Some((a.as_ref(), r.as_ref())),
            _ => None,
        }
    }

    /// The value type of the Prelude's `data Bool = False | True`.
    ///
    /// `Bool` is an ordinary declared sum type with no type parameters, so this
    /// is nothing but its zero-argument `Data` application. The helper exists so
    /// the compiler's own boolean-producing primitives (`ValueCompare`,
    /// `member`, `atEOF`, `show_bool`, `not`) do not each re-spell it — there is
    /// no `Bool` case in the type system.
    /// The value type of a buffer over `elem`: `FixedBuffer elem`.
    ///
    /// A buffer is an ORDINARY constructor application, exactly like `List a`
    /// or `Maybe a` — there is no separate buffer variant, so every function
    /// that walks a constructor application already walks a buffer. The name is
    /// the one the prelude declares and the one an `instance Num (FixedBuffer
    /// Double)` head spells, which is why there is no second buffer spelling.
    /// A constructor application whose declaring module is `owner`.
    ///
    /// The ONLY way a `ValueTy::Con` is built from a name and an owner; a
    /// caller that resolved a name in a scope already knows the module that
    /// declared it (`<module>.<name>` is the entity identity, §5.5.2).
    pub fn con_named(env: &TypeEnv, name: &str, owner: ModuleId, args: Vec<ValueTy>) -> ValueTy {
        ValueTy::Con(env.intern(name), owner, args)
    }

    /// A BUILTIN constructor application, owned by the module that declares
    /// the constructor (`RLC.base` for `Double`/`Int`/`[]`/`Tuple2`,
    /// `RLC.Classes` for `Bool`/`Maybe`, …).
    ///
    /// This is the compiler's own reference to a language type; a user
    /// declaration of the same spelling is a DIFFERENT entity with a different
    /// owner and must never collapse into this one.
    pub fn builtin_ty(env: &TypeEnv, name: &str, args: Vec<ValueTy>) -> ValueTy {
        ValueTy::Con(env.intern(name), env.builtin_owner(name), args)
    }

    pub fn buffer_ty(env: &TypeEnv, elem: ValueTy) -> ValueTy {
        ValueTy::builtin_ty(env, "FixedBuffer", vec![elem])
    }

    /// The buffer's SAMPLE ELEMENT when `self` is a buffer application
    /// (`FixedBuffer elem`), or `None` for every other type.
    ///
    /// This is the ONLY place the buffer constructor name is recognized: a
    /// caller asks "is this a buffer?" by asking for its element, so no list of
    /// buffer spellings lives anywhere else.
    pub fn buffer_element_ty(&self, env: &TypeEnv) -> Option<&ValueTy> {
        match self {
            ValueTy::Con(name, owner, args)
                if name.is(env, "FixedBuffer")
                    && *owner == env.builtin_owner("FixedBuffer")
                    && args.len() == 1 =>
            {
                args.first()
            }
            _ => None,
        }
    }

    /// Whether `self` is a buffer application (`FixedBuffer elem`).
    pub fn is_buffer(&self, env: &TypeEnv) -> bool {
        self.buffer_element_ty(env).is_some()
    }

    pub fn bool_ty(env: &TypeEnv) -> ValueTy {
        ValueTy::builtin_ty(env, "Bool", Vec::new())
    }

    /// The value type of `data () = ()` — the unit type.
    ///
    /// An ORDINARY declared sum with one nullary constructor, which is why it is
    /// a `Con` and not a leaf: `Show ()` and `() == ()` are instances like any
    /// other's. Its NAME is `()` and no other: Haskell 2010 §4.1.2 puts `()` in
    /// the `gtycon` production, and the Report never spells the type any other
    /// way (measured: `Unit` appears in the whole Report only in the §3.9
    /// section title, never as a type name).
    /// The value type of `type String = [Char]` — Haskell 2010 §6.1.2.
    ///
    /// `String` is a SYNONYM, not a type of its own, so its value type is the
    /// list application `[Char]`. A dedicated leaf was a second representation
    /// of the same type.
    pub fn string_ty(env: &TypeEnv) -> ValueTy {
        ValueTy::builtin_ty(
            env,
            crate::types::ty::LIST_TY,
            vec![ValueTy::builtin_ty(env, "Char", Vec::new())],
        )
    }

    /// Whether `self` denotes `String` — the list of `Char`.
    pub fn is_string_ty(&self, env: &TypeEnv) -> bool {
        matches!(self, ValueTy::Con(n, owner, args)
            if n.is(env, crate::types::ty::LIST_TY)
                && *owner == env.builtin_owner(crate::types::ty::LIST_TY)
                && args.len() == 1
                && matches!(&args[0], ValueTy::Con(c, co, a)
                    if c.is(env, "Char")
                        && *co == env.builtin_owner("Char")
                        && a.is_empty()))
    }

    pub fn unit_ty(env: &TypeEnv) -> ValueTy {
        ValueTy::builtin_ty(env, "()", Vec::new())
    }

    /// The LIFTED `Double` — `data Double = D# Double#`.
    ///
    /// This is the spelling inference PRODUCES (`Con("Double", [])`), and the
    /// one a test must assert: `ValueTy::Double` is the same lifted type written
    /// as an internal leaf, not a second type. Prefer [`TypeEnv::is_double_ty`]
    /// when the question is "is this a Double", because that answers for both
    /// spellings; use this constructor when building a type to compare against.
    pub fn double_ty(env: &TypeEnv) -> ValueTy {
        ValueTy::builtin_ty(env, "Double", Vec::new())
    }

    /// The LIFTED `Int` — `data Int = I# Int#`. The same two-spelling note as
    /// [`TypeEnv::double_ty`]; see also [`TypeEnv::is_int_ty`].
    pub fn int_ty(env: &TypeEnv) -> ValueTy {
        ValueTy::builtin_ty(env, "Int", Vec::new())
    }
}

/// `(a -> List b) -> List a -> List b`: pick the result element type for
/// `concatMap` from the closure's RETURN list element, falling back to the
/// source list element when the return is not a `List`.

/// The type of a single expression: a unary core value type.
///
/// Every `infer_expr` produces one `Ty` (a single value); there is no channel
/// arity any more (`ins`/`outs` vectors are gone). A function value carries a
/// `ValueTy::Thunk(arg, result)`; a constant carries its leaf/scalar type.
#[derive(Debug, Clone, PartialEq)]
pub struct Ty {
    /// The value type of the expression.
    pub vty: ValueTy,
}

impl Ty {
    /// A plain value of type `vty`.
    pub fn value(vty: ValueTy) -> Ty {
        Ty { vty }
    }
    /// Back-compat constructor: a value channel is just a single value.
    pub fn value_channel(vty: ValueTy) -> Ty {
        Ty { vty }
    }
    /// Back-compat constructor for `(0 → 1)` transforms; a non-unary
    /// `(n_in → n_out)` shape no longer exists — both are collapsed to the
    /// single value `t`.
    pub fn uniform(_n_in: usize, _n_out: usize, t: ValueTy) -> Ty {
        Ty { vty: t }
    }
    /// Input arity: always 0 — a `Ty` is a single value (channel arity is gone).
    pub fn arity_in(&self) -> usize {
        0
    }
    /// Output arity: always 1 (a `Ty` is a single value).
    pub fn arity_out(&self) -> usize {
        1
    }
    /// The single output value type (replaces the old `outs[0]`).
    pub fn out(&self) -> &ValueTy {
        &self.vty
    }
}

/// Back-compat alias for the unary expression type.
pub type ArrowTy = Ty;

/// Back-compat alias: every channel is a value type.
pub type Block = ValueTy;

/// How many arguments a function TYPE takes: the number of leading arrows in
/// the nest. `Double -> Double -> Int` is 2; a non-function is 0.
///
/// This is THE arity of a call site (Haskell 2010 §4.3.3: application consumes
/// one arrow), and it is a property of the TYPE. A definition's λ-count is a
/// different question (how many λs its head binds) and is never a substitute —
/// measured on GHC 9.10.3, `f :: Double -> (Double -> Double); f x = \y -> x + y`
/// has ONE λ in its head, TWO arrows in its type, and `f 1.0 2.0` is legal.
pub fn arrow_arity(t: &ValueTy) -> usize {
    let mut n = 0;
    let mut cur = t;
    while let ValueTy::Thunk(_, ret) = cur {
        n += 1;
        cur = ret.as_ref();
    }
    n
}

/// A polymorphic type scheme `∀ vars. C vars => ty`.
///
/// `lam_count` is the number of λ-parameters for this definition (user-defined
/// function arguments). With the unary core the parameters live inside the
/// `Thunk` value type (`f = \a -> \b -> r` has type
/// `Thunk([a], Thunk([b], [r]))`); `lam_count` is retained for the placeholder
/// and lowering paths that count λ-parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct Scheme {
    /// Number of λ-parameters.
    pub lam_count: usize,
    /// Whether the definition SPELLED its parameters (`f x = …`) rather than
    /// binding a λ to a pattern (`f = \x -> …`).
    ///
    /// Haskell 2010 §4.5.5 draws the monomorphism restriction's line between
    /// `pat` and `funlhs`, and the two spellings have the SAME `lam_count` after
    /// currying, so only this flag can tell them apart. `group_type_vars` needs
    /// it to decide whether a group's own variable is already part of the
    /// environment; reading `lam_count` there left
    /// `double = \x -> x * 2.0` un-defaulted (`a -> a` where GHC 9.10.3
    /// measures `Double -> Double`).
    pub wrote_params: bool,
    /// Quantified type variables.
    pub vars: Vec<TypeVarId>,
    /// The class context the scheme REQUIRES: `(class, its type variable)`
    /// pairs, e.g. `Ix i => …` is `[("Ix", i)]`.
    ///
    /// This is the System FC constraint the caller must discharge with a
    /// dictionary. The variable is the id the constraint's variable has in
    /// [`Self::ty`] (and therefore in [`Self::vars`]), so the context and the
    /// type always name the same variable. Only a constraint whose variable the
    /// signature actually mentions is recorded: a context over a declared type
    /// (`Ix Int => …`) is already discharged, and an AMBIGUOUS context
    /// (`C i => Double`, where `i` occurs in no argument or result) has no
    /// variable to pair a dictionary with. Empty for an unconstrained scheme.
    pub constraints: Vec<(String, TypeVarId)>,
    /// The generalized value type.
    pub ty: Ty,
    /// The definition's BODY, when the scheme was registered from one.
    ///
    /// `func_target` follows a first-class value through aliases by reading this
    /// (`f = g`, then `g`'s own body), so the body must travel WITH the scheme it
    /// belongs to. It used to live in a separate `Ctx::decl_bodies` map keyed by
    /// the same name: two tables for one binding, which could disagree and had to
    /// be saved and restored together by hand. One binding, one entry.
    ///
    /// `None` for a scheme with no source body here — a seeded module scheme
    /// carries its own separately, and a synthesized/derived one has none.
    pub body: Option<Expr>,
}

/// A substitution mapping type variables to value types.
#[derive(Debug, Clone, Default)]
pub struct Subst {
    /// The value-type mapping. Value-type variables resolve structurally:
    /// unifying `Var(v)` with a concrete `ValueTy` (e.g. a `Func` signature for
    /// a lambda parameter used as a callee) records the binding here, so HOF
    /// parameter types stay concrete by the time lowering needs them (record
    /// projection needs the Data type, a function parameter needs its Func
    /// signature).
    pub value_map: HashMap<TypeVarId, ValueTy>,
    /// Provenance of a SIGNATURE-declared type variable: the definition whose
    /// `::` introduced it, plus the letter it was written as.
    ///
    /// Haskell 2010 §4.4.1.2: in `f :: a -> b -> c` the three letters are three
    /// DISTINCT universally quantified variables, and only a REPEATED letter
    /// relates two positions. Union-find unification treats every `Var ~ Var`
    /// pair as an equation, so it binds `c := a` and ACCEPTS
    /// `f :: a -> b -> c; f x y = x`, which GHC 9.10.3 rejects.
    ///
    /// Two variables may be identified only when they are the SAME variable;
    /// `(definition, letter)` is what makes "the same" decidable after
    /// freshening, when the numeric ids no longer relate. A signature variable
    /// may still be BOUND to a concrete type — that is instantiation, which is
    /// what a use site does.
    pub rigid_name: HashMap<TypeVarId, (String, String)>,
    /// Active skolem scopes, outermost first. Each scope owns one rigid
    /// variable per binder of a checked `forall`; `mark` is the first id
    /// allocated inside the scope so `level_of(v)` counts the scopes whose
    /// mark is at or below `v` (creation depth).
    pub skolem_scopes: Vec<SkolemScope>,
    /// Every active skolem variable: id -> `(name, context label)` used in
    /// rigid-variable diagnostics.
    pub skolem_name: HashMap<TypeVarId, (String, String)>,
}

/// One active checked `forall`: its first type-variable id and the rigid
/// variables (with their source names and a context label such as
/// `the type expected by the context: forall s. ...`) created inside it.
#[derive(Debug, Clone)]
pub struct SkolemScope {
    /// The first type-variable id allocated inside this scope.
    pub mark: TypeVarId,
    /// Skolem variables created by this scope, in binder order.
    pub skolems: Vec<(TypeVarId, String)>,
    /// The forall's degree: `level` of a variable is the number of active
    /// scopes it was created at or below.
    pub level: usize,
}

// A SCALAR DECLARATION STATES ITS VALUE TYPE AND NOTHING ELSE.
//
// `ScalarType` used to be a struct between the declaration and its denotation,
// and it held exactly one field: the `ValueTy` the name denotes. Every consumer
// took it apart to reach that field, so the name now resolves straight to it
// ([`TypeEntry::Scalar`]) and `NameKind::Scalar` still carries the only fact a
// scalar has. Whether a type is unlifted is asked OF the type
// (`matches!(vty, ValueTy::Prim(_))`) — `Prim` cannot exist without it, so a
// second `Levity` field could only ever agree or be wrong.

/// The registry's answer for one type-level NAME: what, if anything, that name
/// denotes.
///
/// One table answers every question about a type name ([`TypeEnv::type_entry`]),
/// so the declaration check, the resolver, the derived-instance seed, the FFI
/// classification, and the diagnostic renderer can never disagree about which
/// names are types.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeEntry {
    /// A predefined scalar/primitive value type (`String`, `Int#`, …): a name
    /// whose declaration states the VALUE TYPE it denotes and nothing else.
    ///
    /// The payload IS that value type — no wrapper sits between the declaration
    /// and its denotation.
    Scalar(ValueTy),
    /// A type constructor with its type-argument arity: a builtin container
    /// (`List` → 1), a builtin data shape (`Maybe` → 1), or a program
    /// `data`/abstract declaration (`data Box a` → 1, a monomorphic
    /// `data Point` → 0).
    TypeCtor {
        /// Number of type arguments the constructor takes.
        arity: usize,
    },
    /// A `newtype` wrapper.
    Newtype,
    /// A `type` synonym (`type Angles = Double`) and the name it stands for.
    ///
    /// The payload is the FINAL target's source spelling, so a chain of
    /// synonyms reports where it ends (`type HzAlias = Hz` →
    /// `Alias("Hz")`). A compound target keeps its spelling
    /// (`type IntBox = Box Int` → `Alias("Box Int")`), because a
    /// `type_entry` answer is a NAME-shaped entry: the resolved value type is
    /// [`TypeEnv::vty_of_name`]'s answer, not this one's.
    Alias(String),
    /// A type variable: a lowercase name (Haskell 2010 §3.1), which is the
    /// binder / `forall` / class-variable space. Known, but NOT a type — an
    /// unknown type does not exist here, it is a variable.
    Variable,
}

impl TypeEntry {
    /// Whether this entry denotes a TYPE (`false` only for a type variable).
    pub fn is_type(&self) -> bool {
        !matches!(self, TypeEntry::Variable)
    }
}

/// Identifies the module a declaration came from.
///
/// GHC gives every module one scope, and TWO modules may each declare the same
/// name — the collision is then reported at the USE, not the declaration
/// (measured: `Ambiguous occurrence 'Maybe'`). A binding therefore records its
/// module, and the module id is what tells "declared twice here" (an error,
/// `Multiple declarations`) from "declared once here, once there" (ambiguity).
///
/// # Numbering
///
/// **Ids start at 1. `0` is not a module.** It is the `Default` of the field
/// that allocates them ([`TypeEnv`]'s `next_module`), so nothing is ever
/// registered there and no name query answered from `0` can see anything: the
/// import chain it would walk is empty. A test that writes `resolve(name, space,
/// 0)` is asking from nowhere, not from the root — measured:
/// `resolve("[]", _, 0)` answered `Unknown` while the same query from the
/// `Compiler` module answered `Declared`.
///
/// The fixed order is the [`implicit_imports`] list, so every program gets the
/// same four ids before its own module is created:
///
/// | id | module |
/// |----|--------|
/// | 1 | `Compiler` — seeded names (`Maybe`, `Tuple2`, `Array`, the tuple shapes) |
/// | 2 | `prelude` |
/// | 3 | `lazy-prelude` — `Complete` mode only |
/// | 4 | `Rill` |
/// | 5+ | the program's own modules, in the order they are compiled |
///
/// A single-module program is therefore module **5**, and for a headerless file
/// that module is named `Main` (Haskell 2010 §5.1). A module that imports
/// another compiles the import first, so the importer gets the higher id — the
/// last id belongs to the module the caller asked about.
///
/// Ids are an INTERNAL identity, assigned by [`TypeEnv::begin_named_module`];
/// no resolver branches on a particular value. The table is documented because
/// diagnostics and tests print ids, and "module 0" is a question that comes up.
pub type ModuleId = u32;

/// The name spaces Haskell keeps apart (Haskell 2010 §1.4).
///
/// §1.4 lists six: `varid`, `conid`, `varsym`, `consym`, `tycon`, `tyvar`. The
/// two SYMBOL forms are the same two things as the two identifier forms —
/// `(:)` is a `consym` and `Just` is a `conid`, and both are data constructors —
/// so the classes that matter to resolution are FOUR:
///
/// * [`TyCon`](Self::TyCon) — types, synonyms, classes (`tycon`);
/// * [`Con`](Self::Con) — data constructors (`conid`/`consym`);
/// * [`Var`](Self::Var) — values, definitions, class methods
///   (`varid`/`varsym`);
/// * [`TyVar`](Self::TyVar) — type variables (`tyvar`).
///
/// Measured on GHC 9.10.3, each pair is genuinely separate:
///
/// | probe | GHC |
/// |---|---|
/// | `data P = P` then `P :: Int; P = 5` | rejected: "Invalid data constructor `P` in type signature" |
/// | `data C = K` then `data D = K` | `Multiple declarations of K` |
/// | `data a = MkA` beside `f :: a -> a` | "Malformed head of type or class declaration" |
///
/// The first two say `Con` is its own space — a constructor does not share a
/// name with a value or with another constructor, and a lowercase binder is not
/// a way out. The third says `TyCon` and `TyVar` are separate: a type
/// CONSTRUCTOR may not be spelled like a type VARIABLE.
///
/// `Var` and `Con` used to be one space here. That is what made
/// `instance Show Tuple2` report `Ambiguous occurrence`, and it is why a
/// user `data Tuple2` could collide with the builtin pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NameSpace {
    /// A type, synonym, or class (`tycon`).
    TyCon,
    /// A data constructor (`conid` / `consym`).
    Con,
    /// A bound value: a definition, an FFI name, a class method.
    Var,
    /// A type variable (`tyvar`).
    ///
    /// A space of its own so a type constructor can never be mistaken for a
    /// variable: `data a = MkA` is a declaration error, not a shadowing.
    TyVar,
}

/// What a name was declared AS.
#[derive(Debug, Clone)]
pub enum NameKind {
    /// `data N = A | B` — a sum (a one-constructor sum is also this).
    Sum {
        /// The constructors and their fields.
        data: DataInfo,
        /// Type-constructor arity.
        arity: usize,
    },
    /// `data N;` — an opaque HANDLE: nameable, with no constructor, so no
    /// source value can build one. Values exist only through compiler-supplied
    /// primitives (`World`, `STState`, `STRef s a`, the io-stream handles).
    ///
    /// A handle derives no `Eq`/`Ord`: there is nothing to inspect, and GHC
    /// likewise has no such instances for these types.
    ///
    /// This is a variant of its own, not a flag beside a shape. It used to be
    /// `Abstract { data: DataInfo::Opaque, handle: true }` — two declarations
    /// with opposite meaning sharing one variant, distinguishable only by a
    /// `bool` that every consumer had to remember to read. That is the shape
    /// that also let `data [] a = [] | a : [a]` be unexpressible: a flag can be
    /// forgotten, a variant cannot.
    Handle {
        /// Type-constructor arity.
        arity: usize,
    },
    /// A CONTAINER the compiler supplies (`Array i e`, `FixedBuffer a`, `Tape`):
    /// arity only, no constructors to write down, but its values ARE ordinary
    /// data and they derive `Eq`/`Ord`.
    ///
    /// The difference from [`Self::Handle`] is not cosmetic: `Array i e` values
    /// compare structurally (the interpreter's `value_cmp` implements the
    /// order), while a `World` cannot be compared at all.
    Container {
        /// Type-constructor arity.
        arity: usize,
    },
    /// `newtype N = C T` — one constructor wrapping one field.
    Newtype(NewtypeInfo),
    /// `type N = T` — a transparent synonym.
    Alias(TypeExpr),
    /// `typeclass C a where { … }`.
    Class(ClassInfo),
    /// A compiler-supplied constructor (`List`, `Tuple2`, `Maybe`, …). Its arity
    /// stays in [`TypeEnv::ctor_kinds`], which is seeded by
    /// [`TypeEnv::with_builtins`] — a capability table, not a declaration.
    BuiltinCtor,
    /// A DATA CONSTRUCTOR (`Just`, `Mk`, `False`).
    ///
    /// A constructor is a name in the VALUE space, not a type: it has no kind of
    /// its own. Binding it as a `Sum`/`Record` carrying the WHOLE declaration's
    /// shape made `data_of("False")` answer with a type shape, and a reader
    /// could not tell a constructor from the type it belongs to — measured as
    /// `cannot unify Bool with False`.
    ///
    /// The owning type is recorded as a NAME (`of`), which resolves in the
    /// owning module, plus the constructor's index in that declaration.
    Constructor {
        /// The type this constructor builds, as spelled in its declaration.
        of: String,
        /// Index in the owning declaration's constructor list.
        index: usize,
    },
    /// A CLASS METHOD (`show`, `fmap`, `(==)`) — a value-space name declared by
    /// the `typeclass` that owns it.
    ///
    /// The method belongs to the module that declares its CLASS, which is what
    /// makes the collision an ordinary one: a module declaring `class Show`
    /// alongside the Prelude's declares `show` twice, and GHC 9.10.3 reports
    /// `Ambiguous occurrence` at the use. Without this binding the method was
    /// found by scanning every class declaration, so two classes sharing a
    /// method name collapsed into "no class declares it" — measured as
    /// `unknown identifier `show``.
    Method {
        /// The class that declares the method.
        class: String,
        /// THE METHOD'S SCHEME — the same binding record every other name has.
        ///
        /// Haskell 2010 §4.1.2 gives every name ONE type scheme, and a class
        /// method's is `C v => <its signature with v as the class variable>`
        /// (§4.3.1 puts the signature in the class). Holding it here is what
        /// makes a method an ordinary binding: `constraints` carries the class,
        /// so a consumer resolves the dictionary from the TYPE it instantiates
        /// at — the same rule a class-constrained definition's scheme follows —
        /// instead of asking "is this name a method?" at every call site.
        ///
        /// MEASURED before this: `mappend`/`foldl`/`show`/`length` answered
        /// `scheme=false` from `value_of(..).final_scheme()`, so lowering had to
        /// branch on `class_of_method` in ten places and a method used as a
        /// VALUE (`foldl mappend "" xs`) had no record to dispatch on.
        scheme: std::sync::Arc<Scheme>,
    },
    /// A VALUE BINDING (`f`, `q`, `sine`) — a `Decl::Eval` or `Decl::Foreign`
    /// declared by one module.
    ///
    /// A value name lives in the VALUE space (Haskell 2010 §1.4), which is the
    /// space the registry did not record: `space()` answered `Value` only for
    /// [`NameKind::Method`], so `resolve(name, Value, from)` answered `Unknown`
    /// for every ordinary definition and every `foreign` name (measured: `q`,
    /// `sine`). Each consumer then grew its own name→body walk —
    /// `TypeEnv::constrained_sig`, `TypeEnv::foreign_sig`, and lowering's flat
    /// `HashMap<String, Decl>`, whose order came from module IDS rather than
    /// from §5.5.2's own-then-imports (OD-130).
    ///
    /// Binding the name here gives every value ONE owner and ONE lookup, so
    /// shadowing and `Ambiguous occurrence` are decided by `resolve` — the same
    /// rule types already use. The DECLARATION is not copied here: the body
    /// lives in [`ModuleInfo::bodies`], and [`TypeEnv::value_decl`] reads it
    /// from the owning module.
    Value {
        /// How many λ-parameters the binding's body leads with, so a caller can
        /// tell a constant from a function without reading the declaration.
        arity: usize,
    },
    /// A SCALAR type: `Int`, `Double`, `String`, `()`.
    ///
    /// Its properties are the type's own, not a separate registry's: what the
    /// name denotes (`vty`) and whether it is lifted. Both describe ONE type, so
    /// they live with its declaration.
    ///
    /// How a CONSUMER classifies the type is deliberately absent. An FFI role
    /// is decided where the type is used (`role_of_vty`), and a buffer element
    /// is `is_buffer_element_ty` — keeping either here as well gave the same
    /// type two answers that could disagree (measured: `Double` became a
    /// declared `data` type and the registry still described it as something
    /// else).
    Scalar {
        /// The value type the name denotes.
        ///
        /// The ONLY fact a scalar needs: whether it is unlifted is a question
        /// about this value type (`ValueTy::Prim`), not a second field that
        /// could answer differently.
        vty: ValueTy,
    },
}

impl NameKind {
    /// The space this declaration occupies.
    ///
    /// Types, synonyms, classes and constructors share one space; values are the
    /// other (Haskell 2010 §1.4). This model stores only type-space declarations
    /// today — a value binding lives in the inference `Ctx`, which is where its
    /// scheme is built.
    pub fn space(&self) -> NameSpace {
        match self {
            // A method is a VALUE: `show` is an expression-level name, not a
            // type.
            NameKind::Method { .. } => NameSpace::Var,
            // So is an ordinary binding: `f`, `q`, `sine`. §1.4 puts values in
            // their own space, and a `Decl::Eval` is a value declaration
            // whatever its body looks like.
            NameKind::Value { .. } => NameSpace::Var,
            // A DATA CONSTRUCTOR has its OWN space (§1.4 `conid`). Measured on
            // GHC 9.10.3: `data C = K` beside `data D = K` is
            // `Multiple declarations of K`, so a constructor never shares a name
            // with another constructor — and it does not share one with a value
            // either (`data P = P` beside `P = 5` is an error, not a shadow).
            //
            // A constructor is still APPLIED like a value (`Just 1`), which is
            // why resolution has to know both spaces; what it must not do is
            // treat the two as interchangeable.
            NameKind::Constructor { .. } => NameSpace::Con,
            _ => NameSpace::TyCon,
        }
    }

    /// The type-argument arity this declaration has, when it declares a TYPE.
    ///
    /// The ONE projection the kind system needs, so no second table can drift
    /// from the declaration: `data Tuple2 a b` answers 2 because it SAYS `a b`.
    /// Non-type declarations (`Alias`, `Class`, `Signature`) answer `None` —
    /// their arity is not a kind.
    pub fn arity(&self) -> Option<usize> {
        match self {
            NameKind::Sum { arity, .. }
            | NameKind::Handle { arity }
            | NameKind::Container { arity } => Some(*arity),
            NameKind::Newtype(n) => Some(n.arity()),
            _ => None,
        }
    }
}

/// ONE module's declaration of ONE name.
#[derive(Debug, Clone)]
pub struct NameBinding {
    /// Which module declared it.
    pub module: ModuleId,
    /// Which space it lives in.
    pub space: NameSpace,
    /// What kind of declaration it was.
    pub kind: NameKind,
}

/// Every symbol ONE module declares — the OWNERSHIP table.
///
/// This is the structure the design turns on. A name written here belongs to
/// exactly one module, so no other module can erase it: there is no shared slot
/// to overwrite. Resolution reads `symbols[m]` for the module it is asking
/// about (Haskell 2010 §5.5.2), never one global map with an owner annotation.
#[derive(Debug, Clone, Default)]
pub struct ModuleSymbols {
    /// This module's OWN declarations, keyed by `(name, space)`.
    ///
    /// The space is part of the KEY, not a field to filter by afterwards. A
    /// TYPE and a CONSTRUCTOR are different entities even when they spell the
    /// same thing, and the Report keeps them apart by what they can be applied
    /// to: `data [] a = [] | a : [a]` declares the type `[]` (arity 1, usable
    /// in a signature) and the constructor `[]` (nullary, usable in a term);
    /// GHC spells the tuple pair `Tuple2`/`(,)` the same way.
    ///
    /// One record per name could not hold both — measured: registering the
    /// list's constructor over its type made `type_entry_in("[]")` answer
    /// `None`, so the Prelude failed to load with `unknown type name '[]'`.
    pub declared: HashMap<(String, NameSpace), NameBinding>,
    /// Instance entries this module declares: class → type → info.
    ///
    /// Kept per module for PROVENANCE — so a user instance does not destroy a
    /// Prelude one — never for selection: instance selection is global in
    /// Haskell 2010, not name resolution.
    pub instances: HashMap<String, HashMap<String, InstanceInfo>>,
}

/// One module's identity and the modules it imports.
///
/// `imports` is INFRASTRUCTURE, not syntax: rill has no `import` keyword yet, so
/// every source module's list is filled by the compiler (today `[prelude]`).
/// Resolution reads it; nothing else does.
#[derive(Debug, Clone)]
pub struct ModuleInfo {
    /// The module's name, for diagnostics.
    pub name: String,
    /// Modules this one sees. One entity reachable through several of these is
    /// still ONE entity (Haskell 2010 §5.5.2).
    pub imports: Vec<ModuleId>,
    /// The EXPORT LIST this module declares, `None` when it wrote none
    /// (Haskell 2010 §5.2).
    ///
    /// `None` means "everything this module DEFINES" — deliberately not
    /// "everything it can see": §5.2 says "all values, types and classes
    /// **defined in the module** are exported, but **not those that are
    /// imported**". `Some(list)` is the written list, and §5.2 lets an entry be
    /// "an entity that it declares, or that it imports from some other module",
    /// which is how §9's Prelude hands out `Int`.
    pub exports: Option<Vec<String>>,
    /// The MEMBERS each written export entry attaches to its name (§5.2 form 2).
    ///
    /// `exports` stores one flat string per entry, so `Foldable(length, sum)`
    /// keeps its method list here instead. The list IS the surface: `Foldable(..)`
    /// hands out every method, `Foldable(length)` one, and a bare `Foldable`
    /// none. GHC's `Prelude` re-exports a SUBSET of `Foldable`'s methods, so a
    /// surface like its own is not expressible without this field.
    #[cfg_attr(feature = "serde", serde(default))]
    pub export_members: Vec<crate::ast::ImportItem>,
    /// The IMPORT SPEC of each edge (§5.3.1), keyed by the imported module.
    ///
    /// The spec belongs to the EDGE, not to the module: §5.3 makes multiple
    /// imports of one module cumulative, so `import A (x)` and
    /// `import qualified A` are two edges with two specs. Absent = "all the
    /// entities the module exports" (§5.3.1's third form).
    #[cfg_attr(feature = "serde", serde(default))]
    pub import_specs: std::collections::HashMap<ModuleId, crate::ast::ImportSpec>,
    /// The DECLARATIONS this module contributes.
    ///
    /// The module's own half of its contents, beside the names it owns
    /// ([`ModuleSymbols`]): a name says WHAT a module declares, this says what
    /// that declaration IS. A `deriving` clause is read from here, because the
    /// clause belongs to the declaration and the declaration belongs to ONE
    /// module.
    ///
    /// It is a FIELD of the module, never a list beside it: a body has one
    /// OWNER, and a flat list would let a reader reach a declaration it never
    /// imported.
    pub bodies: Vec<Decl>,
    /// The RESOLVED type of every expression this module typed, keyed by its
    /// source span.
    ///
    /// Beside `bodies` because it is the same kind of fact: what this MODULE
    /// contributed. It survives the module for the reason the schemes do — it is
    /// already resolved, so it does not depend on the substitution that produced
    /// it — and it used to be dropped, which is why a Prelude body had no entry
    /// (measured: the Prelude resolved 440 span→type entries and
    /// `into_module_out` returned none of them).
    ///
    /// Keys are source spans, so entries from different modules cannot collide:
    /// each module is its own text.
    pub value_tys: std::collections::HashMap<(usize, usize), ValueTy>,
    /// The type each LITERAL in this module's text was given, keyed by span.
    ///
    /// A literal's type decides its representation, and a span names exactly one
    /// module's source text — so the module that WROTE the literal is the
    /// authority, and a caller that inlines the body must not restate it.
    pub literal_tys: std::collections::HashMap<(usize, usize), ValueTy>,
    /// The COMPILED form of a body, keyed by its index in [`Self::bodies`].
    ///
    /// `bodies` stays the text every [`Span`](crate::error::Span) points at: the
    /// reducer INLINES a definition at its call sites (measured, `even2` grew
    /// 1133 -> 2078 characters because `odd2` was unfolded into it), so writing
    /// results BACK into `bodies` makes one list hold original and unfolded text
    /// at once — and a reader could not tell which body it had.
    ///
    /// A temporary table of THIS module's compilation, like everything else on
    /// `ModuleInfo`: its input is the module's own declarations, its own CAF
    /// statuses and the mode, so the same module reduces identically wherever it
    /// is compiled. Dies with the module; the artefact is [`Ir`](crate::ir::Ir).
    pub reduced: HashMap<usize, Decl>,
    /// EVERY name this module answers, by name space, in ONE table.
    ///
    /// Haskell 2010 §4 puts a signature, a binding, a `data`, a `class` and an
    /// `instance` in ONE category — `topdecl` — and a module is ONE list of them
    /// (`body → { topdecls }`). rill split that category across `bodies`,
    /// `ModuleSymbols::declared`, `TypedModule::decl_schemes` (a flat map with
    /// NO module in its key) and `main_decls`, and one declaration's two halves
    /// were fetched with four separate calls. This is the one table.
    ///
    /// The KEY is `(name, space)` and not `name`: measured, the passing test
    /// `a_type_and_a_value_may_share_a_name` asserts `data P = P { x :: Double };
    /// P = 1.0` is legal — §1.4 keeps the spaces apart, so a bare `String` key
    /// would fuse two legal declarations.
    ///
    /// An INSTANCE is not a row: it has no name. Measured, `Decl::Instance::
    /// name()` answers its CLASS (`"Show"`, `"Eq"`), which is why the Prelude's
    /// 114 declarations appear as 64 distinct names with 15 false collisions —
    /// every one a `Class` against its own `Instance`. §4.3.2 gives an
    /// instance its identity, `(class, type)`, and
    /// [`ModuleSymbols::instances`] already keys it that way.
    pub values: HashMap<(String, NameSpace), ValueDecl>,
}

/// ONE name: the declaration that introduced it, and the TYPE it denotes — as a
/// stage, because §4.5.2 is a two-phase algorithm.
///
/// The name is only how another body refers to one of these; it is not a thing
/// in itself. A declaration may introduce several names (`class C a where
/// { m :: …; n :: … }` is ONE declaration and two value names; `data D = A | B`
/// is one declaration and two constructor names), so the DECLARATION is stored
/// once in [`ModuleInfo::bodies`] and this record points at it by index.
#[derive(Debug, Clone)]
pub struct ValueDecl {
    /// Index into the owning module's `bodies` — the declaration this name
    /// belongs to. An INDEX, not a copy: a copy per name would let two records
    /// that must agree disagree.
    decl: usize,
    /// What the name denotes, as the stage it has reached.
    scheme: SchemeState,
}

/// The stage a name's type is in (Haskell 2010 §4.5.2).
///
/// Inference runs per declaration GROUP (§4.5.1), so a name's type genuinely has
/// stages — a state machine, not an `Option`. The distinction matters:
/// `Pending` and `Placeholder` are LEGAL mid-inference and ILLEGAL at lowering,
/// and an `Option` would answer `None` to both questions.
#[derive(Debug, Clone)]
pub enum SchemeState {
    /// §4.5.2 phase 1 has not reached this name yet.
    Pending,
    /// Phase 1's MONOMORPHIC placeholder: no quantification, shared by the
    /// group. A signed binding's placeholder must be an INSTANCE OF ITS
    /// SIGNATURE (§4.4.1: "each use of `f` is treated as having the declared
    /// type"); an unsigned one starts as a fresh variable.
    Placeholder(Scheme),
    /// Phase 2 done: the principal scheme `∀u. cx ⇒ t`.
    ///
    /// It does NOT vary with the use site. Measured: `f x = x` used at three
    /// types stores ONE scheme (`forall {p}. p -> p`); the three types are three
    /// INSTANTIATIONS (§4.4.1), and an instantiation belongs to the typing of an
    /// expression, never here. Nor is a dictionary stored: measured, `1 + 2 ::
    /// Int` builds 0 dictionaries, no IR instruction names one, and `Ir::dicts`'
    /// only reader is `missing_kernels` (a diagnostic).
    Final {
        scheme: Scheme,
        /// Whether a written `sig` produced this scheme. §4.5.5's monomorphism
        /// restriction treats `f x = e` and `f = \x -> e` differently, and the
        /// two spellings share an arity, so only this flag can tell them apart.
        explicit: bool,
    },
    /// A TYPE-space name (`class`, `data`, `newtype`, `type`, `abstract`): the
    /// answer is a KIND, not a value type (§4.1.1). Decided by the declaration,
    /// so it is never inferred and never `Pending`.
    Kind(Kind),
}

impl ValueDecl {
    /// The record for `name`, pointing at declaration `decl`.
    pub(crate) fn new(decl: usize, scheme: SchemeState) -> Self {
        Self { decl, scheme }
    }

    /// The declaration this name belongs to (an index into the module's bodies).
    pub fn decl_index(&self) -> usize {
        self.decl
    }

    /// The stage this name's type has reached.
    pub fn state(&self) -> &SchemeState {
        &self.scheme
    }

    /// The principal scheme, when this name is a VALUE whose type is decided.
    pub fn final_scheme(&self) -> Option<&Scheme> {
        match &self.scheme {
            SchemeState::Final { scheme, .. } => Some(scheme),
            _ => None,
        }
    }

    /// Whether the scheme came from a written `sig` (§4.5.5).
    pub fn is_explicit(&self) -> bool {
        matches!(self.scheme, SchemeState::Final { explicit: true, .. })
    }

    /// Whether this state exists ONLY while compiling.
    ///
    /// §4.5.2's first phase is bookkeeping, not an answer: a `Pending` name has
    /// no type yet, and a `Placeholder` is the monomorphic variable the group
    /// shares. Neither is a fact about the program, so neither may be written
    /// into an artifact — a reader of the IR that saw one would be reading an
    /// intermediate step as if it were the result.
    pub fn is_transient(&self) -> bool {
        matches!(
            self.scheme,
            SchemeState::Pending | SchemeState::Placeholder(_)
        )
    }

    /// Whether this state is a DECIDED answer: a principal value scheme or a
    /// kind. This is the only state an artifact may carry.
    pub fn is_static(&self) -> bool {
        !self.is_transient()
    }

    /// Whether this name is a TYPE-space declaration answering a kind.
    pub fn is_kind(&self) -> bool {
        matches!(self.scheme, SchemeState::Kind(_))
    }

    /// Whether the type is decided (either a value scheme or a kind).
    pub fn is_final(&self) -> bool {
        matches!(
            self.scheme,
            SchemeState::Final { .. } | SchemeState::Kind(_)
        )
    }
}

/// What a name denotes when read from a particular module.
///
/// Haskell 2010 §5.5.2 draws the three non-`Unknown` cases apart:
///
/// * ONE entity reachable by many routes is ONE answer (`Declared`) — the
///   Report's `d`, exported by `B` and by `C` and still a single `d`.
/// * TWO distinct entities are `Ambiguous` — the Report's `x`. The error is
///   reported at the USE, never at the declaration.
/// * Nothing means `Unknown`.
///
/// There is deliberately NO third tier. A seeded name belongs to the `Compiler`
/// module, so it is an ORDINARY entity: it arrives as `Declared`, and a user
/// declaration of the same name is `Ambiguous` against it, exactly as §5.5.2
/// says. Measured on GHC 9.10.3: a user `data Maybe` beside the Prelude's is
/// `Ambiguous occurrence 'Maybe'`, not a shadow.
#[derive(Debug, Clone)]
pub enum Resolution<'a> {
    /// Exactly one entity: `(module, name)`.
    Declared(&'a NameBinding),
    /// Two or more DISTINCT entities declare the name.
    Ambiguous(Vec<&'a NameBinding>),
    /// Nothing denotes it.
    Unknown,
}

/// The kind of a type-level name or expression: how many type arguments it
/// still expects before it is a type (`*`).
///
/// Haskell 2010's Report types need only `*`, `* -> *`, `* -> * -> *`, so a
/// kind is fully described by that count. There is no kind signature, no kind
/// polymorphism and no promotion in the language, which is exactly why the
/// count can be DERIVED: it is the type-argument arity the registry already
/// records ([`TypeEnv::ctor_kinds`], [`TypeEnv::data_arities`], and the scalar
/// registry), never a second table of names.
///
/// The one thing this representation cannot express is a constructor whose
/// PARAMETER is itself higher-kinded (`Kleisli m a b` with `m :: * -> *`,
/// whose true kind is `(* -> *) -> * -> * -> *`). A parameter's kind is written
/// by a kind signature, which the language does not have; such a parameter is
/// spelled as a type VARIABLE and keeps the kind its context gives it (see
/// [`TypeEnv::require_type_kind`]).
///
/// [`TypeEnv::ctor_kinds`]: TypeEnv::ctor_kinds
/// [`TypeEnv::data_arities`]: TypeEnv::data_arities
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kind {
    /// Number of type arguments the entity still expects: `0` is `*`, `1` is
    /// `* -> *`, `2` is `* -> * -> *`.
    arity: usize,
    /// Whether the type is UNLIFTED — the one axis that decides whether it may
    /// occupy a `*` slot (a type variable, a type constructor's argument).
    ///
    /// Measured on GHC 9.10.3: `Int` has kind `*`, `Int#` has kind
    /// `TYPE IntRep`, and `(Int# -> Int#)` has kind `*` — an ARROW is lifted
    /// whatever its parts are.
    ///
    /// A BOOL, not a `Levity`: unlifted-ness is a property of an UNBOXED type,
    /// and the only unboxed types are `ValueTy::Prim` (`Int#`, `Double#`,
    /// `ByteArray#`). A three-variant enum said "there are kinds of liftedness"
    /// when there are exactly two answers and one of them is derived from the
    /// type itself.
    unlifted: bool,
}

impl Kind {
    /// The kind of a lifted type: `*`.
    pub const TYPE: Kind = Kind {
        arity: 0,
        unlifted: false,
    };

    /// The kind of a constructor expecting `arity` more type arguments
    /// (`arity` 0 is [`Kind::TYPE`]). A constructor's RESULT is always lifted:
    /// `data D t = D t` has kind `* -> *`, so `D` itself is a lifted type
    /// former even though it may take an unlifted field.
    pub fn of_arity(arity: usize) -> Kind {
        Kind {
            arity,
            unlifted: false,
        }
    }

    /// The kind of an UNBOXED primitive (`Int#` is `TYPE IntRep`).
    ///
    /// There is no `of_lifted`: a lifted type is [`Kind::TYPE`] or
    /// [`Kind::of_arity`], and both are the `unlifted: false` case.
    pub fn of_unlifted() -> Kind {
        Kind {
            arity: 0,
            unlifted: true,
        }
    }

    /// The kind of an UNLIFTED type constructor expecting `arity` more type
    /// arguments — GHC's `Array# :: * -> UnliftedType` and
    /// `MutableArray# :: * -> * -> UnliftedType`. Unlike [`Self::of_arity`]
    /// the RESULT is unlifted: an `Array# e` may not occupy a `*` slot.
    pub fn of_unlifted_arity(arity: usize) -> Kind {
        Kind {
            arity,
            unlifted: true,
        }
    }

    /// How many type arguments this kind still expects (`0` for `*`).
    pub fn arity(self) -> usize {
        self.arity
    }

    /// Whether this kind is a TYPE in the arity sense (`0` arguments left) —
    /// true for BOTH `*` and `TYPE IntRep`, because both are fully applied.
    pub fn is_type(self) -> bool {
        self.arity == 0
    }

    /// Whether this kind is a LIFTED type (`*` exactly).
    pub fn is_lifted(self) -> bool {
        self.arity == 0 && !self.unlifted
    }

    /// Apply this kind to `n` type arguments, if it accepts that many.
    ///
    /// `None` when the application supplies MORE arguments than the kind
    /// expects (`Tuple2 Int Int Int`), which is a kind error: the head is not a
    /// constructor of that arity.
    pub fn applied_to(self, n: usize) -> Option<Kind> {
        Some(Kind {
            arity: self.arity.checked_sub(n)?,
            unlifted: self.unlifted,
        })
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // An unlifted type is not `*`; say so, in GHC's vocabulary, so a
        // diagnostic naming the kind does not claim the type is lifted.
        if self.arity == 0 && self.unlifted {
            return f.write_str("an unlifted type");
        }
        f.write_str("*")?;
        for _ in 0..self.arity {
            f.write_str(" -> *")?;
        }
        Ok(())
    }
}

/// One field of a constructor: its optional record NAME, declared type and
/// strictness.
///
/// `name` is `Some` for a record field (Haskell 2010 §4.2.1 selector syntax) and
/// `None` for a positional payload slot — the same field either way, which is
/// the point of [`ConstructorInfo`].
#[derive(Debug, Clone)]
pub struct ConstructorField {
    /// The record field's name, or `None` for a positional payload slot.
    pub name: Option<String>,
    /// The field's declared value type.
    pub ty: ValueTy,
    /// A strict field (`!t`): forced to WHNF at construction.
    pub strict: bool,
}

/// One constructor of a declared data type.
///
/// Haskell 2010 §4.2.1 gives every constructor ONE shape — a list of field
/// types — and record syntax is SUGAR over it that additionally declares
/// selectors. GHC measures the two as the same constructor type:
///
/// ```haskell
/// data A = A { unA :: Int }   -- A :: Int -> A
/// data B = B Int              -- B :: Int -> B
/// ```
///
/// So there is no "record constructor" and no "sum constructor": there is one
/// constructor whose fields may carry names. Keeping them apart made the build
/// paths diverge — one pinned a container from the expected type, the other did
/// not — so a program that worked as `A { unA = e }` failed as `A e`.
#[derive(Debug, Clone)]
pub struct ConstructorInfo {
    /// The constructor's name (`Just`, `A`, `Mk`).
    pub name: String,
    /// Fields in POSITIONAL order.
    pub fields: Vec<ConstructorField>,
}

/// Shape of a declared data type.
#[derive(Debug, Clone)]
pub enum DataInfo {
    /// An algebraic data type: one entry per constructor, in declaration order.
    ///
    /// A product type is the single-constructor case and a sum type the
    /// multi-constructor one — the SAME variant, because Haskell draws no
    /// distinction (see [`ConstructorInfo`]).
    Data(Vec<ConstructorInfo>),
    /// An ABSTRACT (opaque) type: nameable in signatures, but with no
    /// constructors and no fields. Source programs cannot build, project, or
    /// pattern-match one — only compiler-provided primitives produce values of
    /// these types (`World`, `STState`, `STRef s a`).
    Opaque,
}

impl DataInfo {
    /// Every constructor, in declaration order. Empty for an opaque type.
    pub(crate) fn constructors(&self) -> &[ConstructorInfo] {
        match self {
            DataInfo::Data(ctors) => ctors,
            DataInfo::Opaque => &[],
        }
    }

    /// The single constructor of a PRODUCT type; `None` for a sum type with more
    /// than one constructor and for an opaque type.
    pub(crate) fn sole_constructor(&self) -> Option<&ConstructorInfo> {
        match self {
            DataInfo::Data(ctors) if ctors.len() == 1 => ctors.first(),
            _ => None,
        }
    }

    /// The constructor named `name`, if the type declares one.
    pub(crate) fn constructor(&self, name: &str) -> Option<&ConstructorInfo> {
        self.constructors().iter().find(|c| c.name == name)
    }

    /// The fields of the constructor named `name`.
    pub(crate) fn fields_of(&self, name: &str) -> Option<&[ConstructorField]> {
        self.constructor(name).map(|c| c.fields.as_slice())
    }

    /// The field named `field`, with its constructor.
    pub(crate) fn field_named(&self, field: &str) -> Option<(&ConstructorInfo, &ConstructorField)> {
        self.constructors().iter().find_map(|c| {
            c.fields
                .iter()
                .find(|f| f.name.as_deref() == Some(field))
                .map(|f| (c, f))
        })
    }
}

/// A `typeclass` declaration: its type variable and method dictionary.
#[derive(Debug, Clone)]
pub struct ClassInfo {
    /// The class type variable (e.g. `a` in `typeclass Show a`).
    pub var: String,
    /// Kind arity of the class variable, inferred from its use in method
    /// signatures (`f a` -> 1, `f a b` -> 2, bare `a` -> 0).
    pub arity: usize,
    /// Superclass context: `(class, its type variable)` pairs declared in the
    /// `(C1 a, C2 a) =>` prefix, in declaration order. These are the DIRECT
    /// superclasses; see [`TypeEnv::entailed_classes`] for the transitive
    /// closure.
    ///
    /// System FC: a superclass constraint is a FIELD of the subclass
    /// dictionary, so `Ord a`'s dictionary holds `Eq a`'s — that is what makes
    /// `Eq`'s methods resolvable wherever `Ord a` is in scope.
    pub superclasses: Vec<(String, String)>,
    /// Method dictionary: method name → signature type expression.
    pub methods: Vec<(String, crate::ast::TypeExpr)>,
    /// Default method bodies: method name → (params, body). An instance that
    /// omits a method uses its class default (precedence: instance body >
    /// default > error).
    pub defaults: HashMap<String, (Vec<String>, Expr)>,
}

/// A concrete `instance` declaration: which class it implements, the concrete
/// type bound to the class variable, and the method bodies it provides.
#[derive(Debug, Clone)]
pub struct InstanceInfo {
    /// The class this instance implements.
    pub class: String,
    /// The instance head as parsed (`List`, `Kleisli m`, `Tuple2 Int Int`). Used
    /// to derive the class variable's concrete value type (the instance head's
    /// full type) for method-body validation.
    pub head: crate::ast::TypeExpr,
    /// The registry key. A partial head (`Kleisli m`) keys by its constructor;
    /// a fully concrete head keys by its FULL applied type (`Tuple2 Int Int`).
    pub ty: String,
    /// Constraint list: (class, type var), e.g. `(Monad, "m")`.
    pub constraints: Vec<(String, String)>,
    /// Type-constructor args bound by a PARTIAL instance head: `Kleisli m` →
    /// `["m"]` (arity 3 total, 1 bound ⇒ 2 remaining). Empty for a bare or
    /// fully concrete head.
    pub head_args: Vec<String>,
    /// Whether the head is UNIVERSALLY quantified over its type parameters —
    /// `instance Monoid [a]` means "for every `a`", while
    /// `instance Ix (Tuple2 Int Int)` means "only this one".
    ///
    /// This cannot be recovered from `head` + `head_args` (measured, and the
    /// reason OD-67 blocked the dispatch rewrite): a bare head (`TName(crate::types::ty::LIST_TY)`)
    /// and a fully concrete one (`TApp("Tuple2",[Int,Int])`) both have
    /// `head_args == []`, so the ONLY difference is the SHAPE of `head`, which
    /// no pass can read as "for all a". Consequences of guessing instead,
    /// measured earlier: giving a bare head `type_ctor_arity` fresh variables
    /// lets `Con(crate::types::ty::LIST_TY,[Var])` unify with a bare `Int` head; matching by
    /// `type_name_of_vty` alone accepts a `List` instance for any argument
    /// whose head is `List`. A rewrite built on either guess was reverted with
    /// 21 regressions — this field is what makes the correct answer DATA.
    pub head_quantified: bool,
    /// Method bodies: method name → (parameter bindings, body).
    pub methods: HashMap<String, (Vec<String>, Expr)>,
    /// True when EVERY one of this instance's methods is a COMPILER KERNEL
    /// rather than a source equation or a class default: a primitive numeric
    /// instance (`Num Int`, `Num Double`, `Fractional Double`), a buffer
    /// instance (element-wise kernels), or a structurally derived `Eq`/`Ord`
    /// instance.
    ///
    /// NOT the same as "the declaration has no equations": a class whose
    /// instance overrides only its MINIMAL methods and takes the rest from the
    /// class defaults (`instance Enum Int`, where `toEnum`/`fromEnum` are
    /// kernels and `succ`/`pred`/`enumFrom*` are §9 defaults) has an empty body
    /// yet must NOT be kernel-only, or every defaulted method would be reported
    /// as "has no kernel".
    ///
    /// Dispatch for such an instance does not look for a body — it selects the
    /// kernel for the (class, type, method) triple. This is the System FC
    /// analogue of a primitive dictionary.
    pub primitive: bool,
    /// True when this instance was declared by a compiler prelude
    /// ([`PRELUDE`]) or derived
    /// from one (a superclass template, a structural `Eq`/`Ord` marker).
    ///
    /// Such bodies are trusted compiler machinery and are not re-validated
    /// against the USER's data environment: a user `data` declaration may
    /// legally shadow a builtin record name (a program declaring its own
    /// `Tuple2`), which would make a prelude body's field names untypeable
    /// against the shadowed shape. Their bodies still type at every CALL SITE.
    ///
    /// The flag lives on the DECLARATION, not on the `(class, type)` key: a
    /// user instance that replaces a prelude key (`instance Monad IO`) gets a
    /// fresh `InstanceInfo` with `from_prelude: false`, so it is validated like
    /// any other user instance.
    pub from_prelude: bool,
    /// The module that WROTE the instance head and body (Haskell 2010 §5.5.2:
    /// a name in a declaration resolves where the declaration is written).
    ///
    /// Required to type the body: an instance body must be typed in ITS OWN
    /// module, not the caller's. MEASURED without it — the Prelude's
    /// `Monad IO` bodies were typed in the caller's module, and a user
    /// `data Tuple2 = MyPair Double` (arity 0) then answered the arity question
    /// for the Prelude's own `(,)` (arity 2), because `Symbol` is keyed by
    /// SPELLING: both declarations are `#12`. The body then produced
    /// `Con(Tuple2, [])` and every `do`/`>>=` failed with "applied to 0
    /// argument(s) on one side and 2 on the other".
    pub owner: ModuleId,
}

impl InstanceInfo {
    /// The value type an instance head binds to the class variable, in the
    /// signature converter's spelling (a bare head resolves through the type
    /// environment, an applied one becomes a constructor application).
    pub(crate) fn class_var_ty(&self, env: &TypeEnv, from: ModuleId) -> ValueTy {
        let bare = crate::types::infer::data_field_vty(env, from, &[], &self.head);
        // A head that QUANTIFIES over its parameters must carry them as FRESH
        // VARIABLES, not as an empty argument list. `instance Monoid List` is
        // the rill spelling of `instance Monoid [a]`, so its class variable is
        // `List a` for every `a` — measured, a bare head built `Con(crate::types::ty::LIST_TY,[])`,
        // which then failed to unify with the real `Con(crate::types::ty::LIST_TY,[Var])` on
        // ARITY (OD-67).
        //
        // The decision reads the RECORDED flag, never the shape of `head`: that
        // is what OD-67 established, after two shape-based guesses were measured
        // and reverted (21 regressions).
        match bare {
            ValueTy::Con(name, owner, args) if self.head_quantified && args.is_empty() => {
                // IN THE HEAD'S OWN SCOPE. `type_ctor_arity` asks the whole
                // compilation, so a program's `data Tuple2 = MyPair Double`
                // can answer arity 0 for the INSTANCE's `Tuple2` and leave the
                // empty list in place (measured: `Con(Tuple2, [])`).
                let arity = env.type_ctor_arity_in(&name.as_str(env), from).unwrap_or(0);
                if arity == 0 {
                    return ValueTy::Con(name, owner, args);
                }
                // Placeholder ids, the same convention every declared shape
                // uses (`Tuple2 a b` → `Var(1)`, `Var(2)`); a consumer that needs
                // live variables freshens them.
                ValueTy::Con(
                    name,
                    owner,
                    (0..arity).map(|i| ValueTy::Var((i + 1) as u32)).collect(),
                )
            }
            other => other,
        }
    }
}

/// A class-constrained function definition (`mk p v :: Ix i => Tuple2 i i -> …`).
///
/// Such a definition is NOT a plain function at the CALL SITE: its body mentions
/// methods of the constrained class (`rangeSize` in `rangeSize p`), which are
/// resolved against the GIVEN constraint and have no one concrete instance until
/// a call site fixes the class variable. Its body IS type-checked once, at load,
/// under the abstract dictionary (design §3.0) — an ill-typed constrained body is
/// rejected immediately, and every method call inside it records the given
/// witness in [`TypedModule::dict_selections`].
///
/// [`TypedModule::dict_selections`]: crate::types::infer::TypedModule::dict_selections
///
/// What remains per call site is DISPATCH: each call specializes the body with
/// the concrete class-variable type and the bound instance (compile-time
/// β-substitution, never a runtime dictionary). That specialisation is the
/// transitional model this registry exists for; the dictionary design replaces
/// it with a passed dictionary argument (design §3.7 step 8). See
/// [`TypeEnv::constrained_sigs`] and `lower::lower_constrained_apply`.
///
/// Limits of the per-call-site model (all deliberate, all diagnosed):
///
/// - A definition that references itself from its own body cannot be
///   specialized: the recursive call's class variable is only solved by the
///   enclosing call site, which is exactly the expansion in flight. Direct
///   self-recursion is already rejected by the general fragment-recursion check
///   (`recursive function call: …`); recursion that reaches lowering through an
///   indirection (a `where` binding) is caught by the specialization guard
///   (`recursive class-constrained definition …`) instead of looping.
/// - The specialization is an ordinary value construct. There is no separate
///   buffer-`Apply` path: a buffer is a value, so a call that cannot be
///   specialized is reported as an ordinary lowering failure.
/// - A BARE reference (`f = mk`) has no call site at which to solve the class
///   variable; lowering reports `cannot use class-constrained definition …
///   without applying it`. The reducer likewise never inlines such a reference
///   (β-reducing the deferred body would lower it against an unsolved variable).
///
/// A class-constrained definition is an ORDINARY [`crate::ast::Decl::Eval`]:
/// there is no second record for it. The definition already carries its
/// signature (`Decl::Eval::sig`), its body — whose leading λ-nest IS its
/// parameter list (Haskell 2010 §4.4.3.1) — and its `where` block. The former
/// `ConstrainedDef` struct stored those four fields again, with `params`/`body`
/// pre-computed by [`peel_lambda_nest`]: the same view
/// [`crate::types::infer::decl_head_params`] borrows on demand.
///
/// [`TypeEnv::constrained_sigs`] is therefore the SIGNATURE of each such
/// definition, not a copy of the definition.
///
/// The first `arity` parameters of a λ-nest, and the body inside them —
/// BORROWED, one node per parameter.
///
/// The parser turns `f a b = e` into a bare binding whose body is
/// `\a -> \b -> e` and clears the definition's `params` (see
/// `parser::curry_decls_in`), so a definition's formal parameters ARE its body's
/// leading λs. `arity` says how many of those λs belong to the head rather than
/// to a function-valued body.
///
/// Nothing is built. A lambda binds ONE parameter, so walking the chain yields
/// the parameters in order and each level's `body` is the remaining nest — a
/// caller that wants the inside gets the innermost level's `body` for free.
///
/// The predecessor returned `(Vec<Param>, Expr)` and therefore CLONED the whole
/// chain to materialize a flat list — the n-ary shape this model does not have.
/// Its `params` seed argument was passed `&[]` by every caller, which is what
/// made that list pure glue.
/// The names bound by a body's leading λ-nest, in order.
///
/// A method equation's parameters ARE its body's leading λs (Haskell 2010
/// §4.4.3.1), so this is how a registry that wants the NAMES asks for them.
/// Reads until the first non-λ, because a method body's own inner λs are not
/// parameters of the method.
pub(crate) fn lambda_param_names(body: &Expr, arity: usize) -> Vec<String> {
    peel_lambda_nest(arity, body)
        .0
        .into_iter()
        .map(|p| p.name.clone())
        .collect()
}

pub(crate) fn peel_lambda_nest(arity: usize, body: &Expr) -> (Vec<&crate::ast::Param>, &Expr) {
    let mut params = Vec::new();
    let mut cur = body;
    while params.len() < arity {
        match cur {
            Expr::Lambda { param, body, .. } => {
                params.push(param.as_ref());
                cur = body;
            }
            _ => break,
        }
    }
    (params, cur)
}

/// One `newtype` declaration: its parameters, constructor name and the single
/// field that constructor wraps.
///
/// The payload stays a SOURCE expression (`TypeExpr`) rather than a resolved
/// `ValueTy`, exactly like a `type` synonym's target: a declaration may name a
/// type declared later, and resolving one needs the whole [`TypeEnv`]
/// ([`TypeEnv::vty_of_expr`]). Its own parameters are `Var(k)` placeholders in
/// the same 1-based scheme a `data` declaration's fields use, so one resolver
/// serves both.
#[derive(Debug, Clone)]
pub struct NewtypeInfo {
    /// Type parameters, in declaration order (`newtype Box a` → `["a"]`).
    pub tyvars: Vec<String>,
    /// Constructor name (`Box` in `newtype Box a = Box a`).
    pub ctor: String,
    /// The constructor's single field type.
    pub target: TypeExpr,
    /// The module whose text DECLARED this newtype.
    ///
    /// The field type is a [`TypeExpr`], whose names are SPELLINGS — so
    /// resolving them needs a scope, and the only correct one is the module that
    /// wrote them (Haskell 2010 §5.5.2: `<module>.<name>` is the identity).
    /// Resolving in the READER's scope instead picked a different declaration
    /// whenever a program shadowed a name: MEASURED, the Prelude's own
    /// `newtype IO a = IO (State# World -> Tuple2 (State# World) a)` collapsed
    /// `Tuple2` to `Con(Tuple2, [])` under a program declaring
    /// `data Tuple2 = MyPair Double`, and the Prelude's `(>>=)` then failed with
    /// `cannot unify Tuple2 with (State# World, a)`.
    pub owner: ModuleId,
    /// The field's name for a record declaration
    /// (`newtype Age = Age { unAge :: Int }`); `None` when positional.
    pub field: Option<String>,
}

impl NewtypeInfo {
    /// The number of type arguments the wrapper takes (`newtype Box a` → 1).
    pub fn arity(&self) -> usize {
        self.tyvars.len()
    }

    /// The declared field type as a value type, with each parameter left at its
    /// `Var(k)` placeholder — the shape a selector's type substitutes into.
    pub fn field_type(&self, env: &TypeEnv) -> ValueTy {
        let placeholders: Vec<ValueTy> = (0..self.arity())
            .map(|i| ValueTy::Var((i + 1) as u32))
            .collect();
        substitute_tyvars_in(&self.target, &self.tyvars, &placeholders, env, self.owner)
    }

    /// The field's source spelling, used where a NAME-shaped answer is required
    /// (a pattern's fallback label). Not a resolved type: resolving one needs
    /// the whole [`TypeEnv`].
    pub fn target_spelling(&self) -> String {
        match &self.target {
            TypeExpr::TName(n) => n.clone(),
            TypeExpr::TApp(head, _) => head.clone(),
            TypeExpr::TFunc(..) => "->".into(),
            TypeExpr::TForall(_, inner) | TypeExpr::TConstrained(_, inner) => match &**inner {
                TypeExpr::TName(n) => n.clone(),
                TypeExpr::TApp(head, _) => head.clone(),
                _ => String::new(),
            },
            TypeExpr::TUnboxedTuple1(_)
            | TypeExpr::TUnboxedTuple2(_, _)
            | TypeExpr::TUnboxedTuple3(_, _, _) => "(#,#)".into(),
        }
    }
}

impl TypeEnv {
    /// The value type a `newtype` constructor's field denotes, with the
    /// wrapper's own parameters bound to `args`.
    ///
    /// `args` are the type arguments the WRAPPER was applied to
    /// (`Box Double` → `[Double]`); a short or empty list leaves the missing
    /// parameters as fresh-style `Var(k)` placeholders — the same 1-based
    /// scheme [`super::infer::data_field_vty_with_free`] uses, so a bare
    /// `Box` and a `Box Double` resolve through one path.
    /// The wrapper's type arguments, recovered from a field type its
    /// constructor application produced.
    ///
    /// `newtype Box a = Box a` applied to a `Double` yields `[Double]` — the
    /// field IS the parameter. A parameter the field does not mention
    /// (`newtype N a = MkN Int`) keeps its `Var(k)` placeholder, so the position
    /// stays free and unifies with any use. The probe distinguishes each
    /// parameter from every other type variable, so the position is read out of
    /// the DECLARATION rather than guessed from the argument order.
    pub fn newtype_args_from_field(&self, name: &str, field: &ValueTy) -> Vec<ValueTy> {
        let Some(info) = self.newtype_info(name) else {
            return Vec::new();
        };
        let probes: Vec<ValueTy> = (0..info.arity())
            .map(|k| ValueTy::Var(u32::MAX - k as u32))
            .collect();
        let probed = substitute_tyvars_in(&info.target, &info.tyvars, &probes, self, info.owner);
        (0..info.arity())
            .map(|i| {
                probe_slot(&probed, field, u32::MAX - i as u32)
                    .unwrap_or(ValueTy::Var((i + 1) as u32))
            })
            .collect()
    }

    /// The record type that DECLARES a field-selector name, and that field's
    /// declared value type.
    ///
    /// A selector is an ordinary function of its record (Haskell 2010 §4.2.1),
    /// so `data P = P { x :: Double }` introduces `x :: P -> Double`. This is the
    /// ONE query that answers "which record does this name project", over BOTH
    /// declaration forms — a `data` record (including the builtin shapes like
    /// `Tuple2`) and a `newtype` record (`newtype Age = Age { unAge :: Int }`).
    ///
    /// The field type keeps the record's own parameters at their `Var(k)`
    /// placeholder, which is exactly what a selector's signature needs: the
    /// caller substitutes its concrete arguments through
    /// [`super::infer::substitute_field_params`].
    ///
    /// `None` when no declared record has that field. A name declared by TWO
    /// records is an error GHC reports at the declaration (measured: 9.10.3
    /// says `Multiple declarations of 'x'`), so it is not silently resolved
    /// here — see [`Self::field_is_ambiguous`].
    /// The TYPE a constructor name belongs to.
    ///
    /// A constructor is its own name (Haskell 2010 §4.1.2): `data R = Mk { x }`
    /// declares type `R` and constructor `Mk`. Resolving `Mk` to `R` is what
    /// lets a constructor APPLICATION type as `R` — without it the constructor
    /// name was used as the type name and the result unified with nothing.
    ///
    /// Returns `None` when no declared constructor has that name, and also when
    /// the name is AMBIGUOUS (declared by two modules).
    pub fn type_of_ctor(&self, ctor: &str, from: ModuleId) -> Option<String> {
        // A constructor has its OWN space (Haskell 2010 §1.4 `conid`). The
        // `Sum` arm stays because a DECLARATION whose single constructor shares
        // its spelling (`data R = R { … }`) is also reachable through the type
        // name, which lives in `TyCon`.
        match self.resolve(ctor, NameSpace::Con, from) {
            Resolution::Declared(b) => match &b.kind {
                NameKind::Constructor { of, .. } => Some(of.clone()),
                _ => None,
            },
            _ => match self.resolve(ctor, NameSpace::TyCon, from) {
                Resolution::Declared(b) => match &b.kind {
                    NameKind::Sum { data, .. }
                        if data.constructors().iter().any(|c| c.name == ctor) =>
                    {
                        Some(ctor.to_string())
                    }
                    _ => None,
                },
                _ => None,
            },
        }
    }

    /// [`Self::type_of_ctor`] WITH the module that DECLARES the constructor.
    ///
    /// The bare name is not enough: a user `data Tuple2 = T Double` gives the
    /// VALUE name `Tuple2` a declaration in the user's module, so resolving the
    /// TYPE `Tuple2` from a reader's scope answers the USER's type while the
    /// constructor being built (`(,)`) belongs to the BUILTIN one. Measured:
    /// `(1, 0)` reported "`(,)` is not a constructor" beside a user
    /// `data Tuple2` — the type name was resolved in the wrong module, and the
    /// answer is exactly the owner that resolution already found and dropped.
    pub fn type_owner_of_ctor(&self, ctor: &str, from: ModuleId) -> Option<(String, ModuleId)> {
        match self.resolve(ctor, NameSpace::Con, from) {
            Resolution::Declared(b) => match &b.kind {
                NameKind::Constructor { of, .. } => Some((of.clone(), b.module)),
                _ => None,
            },
            _ => match self.resolve(ctor, NameSpace::TyCon, from) {
                Resolution::Declared(b) => match &b.kind {
                    NameKind::Sum { data, .. }
                        if data.constructors().iter().any(|c| c.name == ctor) =>
                    {
                        Some((ctor.to_string(), b.module))
                    }
                    _ => None,
                },
                _ => None,
            },
        }
    }

    /// Whether a declared type is a RECORD: its single constructor names its
    /// fields (`data R = Mk { x: Int }`), as opposed to a positional payload
    /// (`data R = Mk Int`) or a sum.
    /// Whether the CONSTRUCTOR `ctor` of type `ty` is a record (its fields have
    /// names). A sum's constructors differ (`data R = S | R { num }`), so the
    /// question is per constructor, never per type.
    pub fn ctor_is_record(&self, ty: &str, ctor: &str, from: ModuleId) -> bool {
        self.data_of(ty, from)
            .and_then(|i| i.constructors().iter().find(|c| c.name == ctor))
            .is_some_and(|c| c.fields.iter().any(|f| f.name.is_some()))
    }

    pub fn is_record_shape(&self, ty: &str, from: ModuleId) -> bool {
        self.data_of(ty, from).is_some_and(|info| {
            info.constructors()
                .first()
                .is_some_and(|c| c.fields.iter().any(|f| f.name.is_some()))
        })
    }

    pub fn record_of_field(&self, field: &str, from: ModuleId) -> Option<(String, usize, ValueTy)> {
        // `data` records first: a declared type's fields are positional, and the
        // index is what the projection instruction reads.
        //
        // The scan is over the VISIBLE modules, not the whole registry: a
        // selector is usable only when the record that declares it is
        // reachable, and scanning further afield silently resolved field names
        // the reader never imported.
        for (name, info) in self.data_entries_from(from) {
            for ctor in info.constructors() {
                if let Some(idx) = ctor
                    .fields
                    .iter()
                    .position(|f| f.name.as_deref() == Some(field))
                {
                    return Some((name, idx, ctor.fields[idx].ty.clone()));
                }
            }
        }
        // A record-style newtype has exactly one field, so its index is 0.
        for (name, info) in self.newtype_entries_from(from) {
            if info.field.as_deref() == Some(field) {
                return Some((name, 0, info.field_type(self)));
            }
        }
        None
    }

    /// Whether MORE THAN ONE declared record uses `field` as a selector name.
    ///
    /// GHC 9.10.3 rejects the declaration itself (`Multiple declarations of
    /// 'x'`), so a program cannot reach this state through the standard; the
    /// query exists so the selector path can refuse to guess rather than pick
    /// one of them.
    pub fn field_is_ambiguous(&self, field: &str, from: ModuleId) -> bool {
        let mut hits = 0usize;
        for (_, info) in self.data_entries_from(from) {
            hits += info
                .constructors()
                .iter()
                .filter(|c| c.fields.iter().any(|f| f.name.as_deref() == Some(field)))
                .count();
        }
        hits += self
            .newtype_entries_from(from)
            .filter(|(_, i)| i.field.as_deref() == Some(field))
            .count();
        hits > 1
    }

    /// The wrapper a newtype CONSTRUCTOR builds, if `name` is one.
    /// A `data` constructor is found by scanning `data_types`; a newtype's
    /// constructor is its own name (`newtype N a = MkN a`), so this is the one
    /// query every constructor resolver asks instead of assuming the
    /// constructor is spelled like the type.
    pub fn newtype_of_ctor(&self, name: &str) -> Option<&str> {
        // DERIVED, not a second table: a newtype's `NewtypeInfo` already carries
        // its constructor name, so the reverse map was a copy that could drift
        // (measured: it was written on every newtype registration and never
        // disagreed — because it was the same fact twice).
        //
        // Sorted by module id so the answer does not depend on hash order.
        let mut ids: Vec<ModuleId> = self
            .symbols
            .iter()
            .filter(|(_, syms)| {
                syms.declared
                    .values()
                    .any(|b| matches!(&b.kind, NameKind::Newtype(n) if n.ctor == name))
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            // The answer is the WRAPPER's name (`N` in `newtype N a = MkN a`),
            // not the constructor's: every caller wants the type the constructor
            // builds. That is the declared NAME, which is the map's key.
            for ((declared, _space), b) in &syms.declared {
                if let NameKind::Newtype(n) = &b.kind {
                    if n.ctor == name {
                        return Some(declared.as_str());
                    }
                }
            }
        }
        None
    }

    pub fn newtype_field_vty(&self, name: &str, args: &[ValueTy]) -> Option<ValueTy> {
        self.newtype_field_vty_with(name, args)
    }

    /// The wrapper type a CONSTRUCTOR builds, as the module `from` can see it.
    ///
    /// [`Self::newtype_of_ctor`] scans every module that declares a newtype and
    /// answers the first by MODULE ID — creation order, not visibility. That is
    /// wrong in the same way [`Self::newtype_info`] was: it finds only the
    /// declarations the COMPILER happened to register first, so a user
    /// `data Maybe = MyM Double` was not found at all and `MyM 1.0` fell through
    /// to the sum path, which reported "`MyM` is applied to more arguments than
    /// its type takes: `Maybe` is not a function".
    ///
    /// This walks the IMPORT GRAPH instead, which is what §5.5.2 makes the
    /// reader's scope. A newtype and its constructor are one entity, so the
    /// constructor is found exactly where the type would be.
    pub fn newtype_of_ctor_from(&self, ctor: &str, from: ModuleId) -> Option<&str> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        let mut order: Vec<ModuleId> = Vec::new();
        self.collect_dependency_order(from, &mut seen, &mut order);
        for id in order {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            for ((declared, _space), b) in &syms.declared {
                if let NameKind::Newtype(n) = &b.kind {
                    if n.ctor == ctor {
                        return Some(declared.as_str());
                    }
                }
            }
        }
        None
    }

    /// [`Self::newtype_field_vty`] with an explicit binding for every declared
    /// parameter. `args` shorter than the parameter list fills the rest from the
    /// `Var(k)` placeholder scheme.
    pub fn newtype_field_vty_with(&self, name: &str, args: &[ValueTy]) -> Option<ValueTy> {
        // THE DECLARATION'S OWN SCOPE, not the whole environment.
        //
        // This is the order-free entry point, so it cannot take a reader's
        // module — but it does not need one: a newtype's FIELD belongs to the
        // module that declared the wrapper, and `NewtypeInfo::owner` is exactly
        // that. Resolving the field's names in "whoever is reading" is what let
        // a program's `data Tuple2 = MyPair Double` collapse the Prelude's own
        // `Tuple2 (State# World) a` field to `Con(Tuple2, [])` (measured).
        if let Some(info) = self.newtype_info(name).filter(|i| i.owner != 0) {
            return self.newtype_field_vty_from(name, args, info.owner);
        }
        let info = self.newtype_info(name)?;
        // Bind each declared parameter to the caller's argument, defaulting to
        // its placeholder position.
        let mut bound: Vec<ValueTy> = Vec::with_capacity(info.tyvars.len());
        for (i, _) in info.tyvars.iter().enumerate() {
            bound.push(args.get(i).cloned().unwrap_or(ValueTy::Var((i + 1) as u32)));
        }
        Some(substitute_tyvars_in(
            &info.target,
            &info.tyvars,
            &bound,
            self,
            info.owner,
        ))
    }
}

/// The sub-type standing where `probe` sits in `probed`, taken from the SAME
/// position in `concrete`. `None` when the probe does not occur there (a phantom
/// parameter) or the shapes disagree.
fn probe_slot(probed: &ValueTy, concrete: &ValueTy, probe: u32) -> Option<ValueTy> {
    match (probed, concrete) {
        (ValueTy::Var(v), other) if *v == probe => Some(other.clone()),
        (ValueTy::Con(f, fo, pa), ValueTy::Con(g, go, ca))
            if f == g && fo == go && pa.len() == ca.len() =>
        {
            pa.iter()
                .zip(ca.iter())
                .find_map(|(p, c)| probe_slot(p, c, probe))
        }
        (ValueTy::Thunk(pa, pr), ValueTy::Thunk(ca, cr)) => {
            probe_slot(pa, ca, probe).or_else(|| probe_slot(pr, cr, probe))
        }
        (ValueTy::UnboxedTuple1(pa), ValueTy::UnboxedTuple1(ca)) => probe_slot(pa, ca, probe),
        (ValueTy::UnboxedTuple2(pa, pb), ValueTy::UnboxedTuple2(ca, cb)) => {
            probe_slot(pa, ca, probe).or_else(|| probe_slot(pb, cb, probe))
        }
        (ValueTy::UnboxedTuple3(pa, pb, pc), ValueTy::UnboxedTuple3(ca, cb, cc)) => {
            probe_slot(pa, ca, probe)
                .or_else(|| probe_slot(pb, cb, probe))
                .or_else(|| probe_slot(pc, cc, probe))
        }
        _ => None,
    }
}

/// Substitute a declaration's type parameters into a source type expression and
/// resolve it against `env`, in `owner`'s SCOPE.
///
/// A name that is one of `tyvars` becomes the corresponding `bound` type; a name
/// outside the list resolves through the environment exactly as a signature
/// would. This is the one place a parameterised DECLARATION's field becomes a
/// value type, so a `data` field and a `newtype` field agree by construction.
///
/// `owner` is the module whose text wrote `te` — the declaring module for a
/// field type (see [`NewtypeInfo::owner`]). `ModuleId::default()` is a
/// COMPILER-BUILT type: it has no source text, so the unscoped name space is the
/// best available answer and the behaviour is unchanged.
///
/// MEASURED, and why this exists: the Prelude's `newtype IO a = IO (State# World
/// -> Tuple2 (State# World) a)` field was resolved in whatever module happened to
/// be typing, so a program declaring `data Tuple2 = MyPair Double` collapsed it
/// to `Con(Tuple2, [])` and the Prelude's own `(>>=)` failed with
/// `cannot unify Tuple2 with (State# World, a)`.
fn substitute_tyvars_in(
    te: &TypeExpr,
    tyvars: &[String],
    bound: &[ValueTy],
    env: &TypeEnv,
    owner: ModuleId,
) -> ValueTy {
    // AN OWNERLESS NODE HAS NO SCOPE, and answering from the whole table is how
    // a `TypeCtor` collapsed to `Con(Tuple2, [])` (measured: the unscoped form
    // never fills a parameterised type's arguments). `Module` carries the id, so
    // an ownerless call still resolves in a REAL scope — the module asking.
    let resolve = |n: &str| -> Option<ValueTy> { env.vty_of_name_in(n, owner) };
    match te {
        TypeExpr::TName(n) => match tyvars.iter().position(|t| t == n) {
            Some(k) => bound
                .get(k)
                .cloned()
                .unwrap_or(ValueTy::Var((k + 1) as u32)),
            None => {
                let r = resolve(n).unwrap_or_else(|| {
                    ValueTy::Con(env.intern(n), env.tycon_owner_in(n, owner), Vec::new())
                });
                r
            }
        },
        TypeExpr::TApp(head, args) => {
            let head_is_param = tyvars.iter().position(|t| t == head);
            let head_ty = match head_is_param {
                Some(k) => bound
                    .get(k)
                    .cloned()
                    .unwrap_or(ValueTy::Var((k + 1) as u32)),
                // THE ARITY OF THE DECLARATION THE OWNER SEES, so
                // `Tuple2 (State# World) a` keeps its two arguments.
                None => match resolve(head) {
                    // KEEP THE ARGUMENTS THE DECLARATION GIVES.
                    //
                    // This used to discard them (`Con(sym, Vec::new())`) and
                    // rely on the arms below to re-apply the syntactic
                    // arguments — but those arms only fire when the collected
                    // list is NON-empty, so a bare `TName` head left
                    // `Con(Tuple2, [])`, a TYPE CONSTRUCTOR used as a type.
                    // MEASURED: that is the `Con(#12, [])` that broke every
                    // prelude body mentioning the pair.
                    Some(ValueTy::Con(sym, sym_owner, declared)) => {
                        ValueTy::Con(sym, sym_owner, declared)
                    }
                    Some(other) => other,
                    None => ValueTy::Con(
                        env.intern(head),
                        env.tycon_owner_in(head, owner),
                        Vec::new(),
                    ),
                },
            };
            let arg_tys: Vec<ValueTy> = args
                .iter()
                .map(|a| substitute_tyvars_in(a, tyvars, bound, env, owner))
                .collect();
            match head_ty {
                // THE SYNTACTIC ARGUMENTS WIN when there are any: `Tuple2 X Y`
                // means those two parameters, so the slots take them in order.
                // A BARE head (`TName`) has none, and then the DECLARED slots
                // stay — an empty list here is what made `Con(Tuple2, [])`, a
                // type constructor used as a type.
                ValueTy::Con(h, h_owner, declared) if !arg_tys.is_empty() => {
                    let mut filled = declared;
                    for (slot, actual) in filled.iter_mut().zip(arg_tys.iter()) {
                        *slot = actual.clone();
                    }
                    if filled.len() < arg_tys.len() {
                        filled.extend(arg_tys.iter().skip(filled.len()).cloned());
                    }
                    ValueTy::Con(h, h_owner, filled)
                }
                other => other,
            }
        }
        TypeExpr::TFunc(args, ret) => {
            let mut ty = substitute_tyvars_in(ret, tyvars, bound, env, owner);
            for a in args.iter().rev() {
                ty = ValueTy::thunk(substitute_tyvars_in(a, tyvars, bound, env, owner), ty);
            }
            ty
        }
        TypeExpr::TForall(fvars, inner) => {
            // A forall target (`newtype N = N (forall a. ...)`, data field):
            // bound ids live above the shape placeholders and any bound
            // arguments.
            let base = 1024u32;
            let mut vars = Vec::with_capacity(fvars.len());
            let mut tyvars2: Vec<String> = tyvars.to_vec();
            let mut bound2: Vec<ValueTy> = bound.to_vec();
            for (i, name) in fvars.iter().enumerate() {
                let id = base + i as u32;
                vars.push((id, name.clone()));
                tyvars2.push(name.clone());
                bound2.push(ValueTy::Var(id));
            }
            let (constraints, body_te) = match inner.as_ref() {
                TypeExpr::TConstrained(cs, body) => {
                    let cons = cs
                        .iter()
                        .filter_map(|(class, v)| {
                            tyvars2
                                .iter()
                                .position(|t| t == v)
                                .filter(|k| *k >= tyvars.len())
                                .map(|k| (class.clone(), vars[k - tyvars.len()].0))
                        })
                        .collect();
                    (cons, body.as_ref())
                }
                other => (Vec::new(), other),
            };
            let body = substitute_tyvars_in(body_te, &tyvars2, &bound2, env, owner);
            ValueTy::Forall(Box::new(PolyTy {
                vars,
                constraints,
                body,
            }))
        }
        TypeExpr::TConstrained(_, inner) => substitute_tyvars_in(inner, tyvars, bound, env, owner),
        TypeExpr::TUnboxedTuple1(a) => {
            ValueTy::UnboxedTuple1(Box::new(substitute_tyvars_in(a, tyvars, bound, env, owner)))
        }
        TypeExpr::TUnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(substitute_tyvars_in(a, tyvars, bound, env, owner)),
            Box::new(substitute_tyvars_in(b, tyvars, bound, env, owner)),
        ),
        TypeExpr::TUnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(substitute_tyvars_in(a, tyvars, bound, env, owner)),
            Box::new(substitute_tyvars_in(b, tyvars, bound, env, owner)),
            Box::new(substitute_tyvars_in(c, tyvars, bound, env, owner)),
        ),
    }
}

/// ONE MODULE, seen as the unit a name query is asked IN.
///
/// `ModuleId` alone is a POSITION — the order a module happened to be created
/// in — so passing it as a separate argument let every intermediate layer
/// forward a number it could not interpret, while nothing forced the query to
/// respect the scope that number names. A `Module` binds the environment and
/// the id TOGETHER: "resolve this name here" becomes ONE value that cannot be
/// half-supplied.
///
/// `Copy`, and built on demand (`Ctx::m()`), so no structure has to carry a
/// lifetime for it.
#[derive(Clone, Copy)]
pub struct Module<'a> {
    env: &'a TypeEnv,
    id: ModuleId,
}

impl<'a> Module<'a> {
    /// The module `id`, read in `env`.
    pub fn new(env: &'a TypeEnv, id: ModuleId) -> Self {
        Self { env, id }
    }

    /// The id this module was registered under.
    pub fn id(&self) -> ModuleId {
        self.id
    }

    /// The environment this module is read in.
    pub fn env(&self) -> &'a TypeEnv {
        self.env
    }

    /// The module's name, for diagnostics.
    pub fn name(&self) -> &str {
        self.env.module_name(self.id)
    }

    /// What `name` denotes in THIS module's scope (Haskell 2010 §5.5.2).
    pub fn resolve(&self, name: &str, space: NameSpace) -> Resolution<'a> {
        self.env.resolve(name, space, self.id)
    }

    /// The declared `data`/abstract shape `name` denotes here.
    pub fn data_of(&self, name: &str) -> Option<&'a DataInfo> {
        self.env.data_of(name, self.id)
    }

    /// The type-constructor arity `name` has here.
    ///
    /// SCOPED, which is the whole point: the answer belongs to ONE declaration,
    /// so a program's `data Maybe = MyM Double` answers 0 here even though the
    /// prelude's `Maybe` (arity 1) is also reachable.
    pub fn type_ctor_arity(&self, name: &str) -> Option<usize> {
        self.env.type_ctor_arity_in(name, self.id)
    }

    /// How many visible modules declare `name`.
    pub fn binding_count(&self, name: &str, space: NameSpace) -> usize {
        self.env.binding_count_in(name, space, self.id)
    }

    /// Whether more than one visible module declares the TYPE `name`.
    pub fn type_is_ambiguous(&self, name: &str) -> bool {
        self.env.type_is_ambiguous_in(name, self.id)
    }

    /// What `name` denotes here: scalar, synonym, newtype, type constructor, or
    /// a type variable.
    pub fn type_entry(&self, name: &str) -> Option<TypeEntry> {
        self.env.type_entry_in(name, self.id)
    }

    /// Every binding of `name` this module can see, in import-graph order.
    pub fn declarations_of(&self, name: &str) -> Vec<&'a NameBinding> {
        self.env.declarations_of_graph(name, self.id)
    }

    /// The class `name` denotes here.
    pub fn class_of(&self, name: &str) -> Option<&'a ClassInfo> {
        self.env.class_of(name, self.id)
    }

    /// The class declaring `method`, as visible here.
    pub fn class_of_method(&self, method: &str) -> Option<String> {
        self.env.class_of_method(method, self.id)
    }

    /// The instance of `class` at `ty_key` visible here.
    pub fn instance_of(&self, class: &str, ty_key: &str) -> Option<&'a InstanceInfo> {
        self.env.instance_of(class, ty_key, self.id)
    }

    /// The `(owner type, owner module)` of `name` when it is a constructor.
    pub fn constructor_owner_of(&self, name: &str) -> Option<(String, ModuleId)> {
        self.env.constructor_owner_of(name, self.id)
    }

    /// The type-constructor arity `name` has here.
    pub fn arity_of(&self, name: &str) -> Option<usize> {
        self.env.arity_of(name, self.id)
    }

    /// The declared signature `name` carries here.
    pub fn signature_of(&self, name: &str) -> Option<&'a TypeExpr> {
        self.env.signature_of(name, self.id)
    }

    /// The constrained-definition signature `name` carries here.
    pub fn constrained_sig(&self, name: &str) -> Option<&'a TypeExpr> {
        self.env.constrained_sig(name, self.id)
    }

    /// Whether `name` is a class-constrained definition here.
    pub fn is_constrained(&self, name: &str) -> bool {
        self.env.is_constrained(name, self.id)
    }

    /// Every declared `data` type this module can see, with its declaring module.
    pub fn data_entries(&self) -> Vec<(String, DataInfo, ModuleId)> {
        self.env.data_entries_from_module(self.id)
    }

    /// Every declared class `(name, info)` this module can see.
    pub fn class_entries(&self) -> Vec<(String, ClassInfo)> {
        self.env.class_entries_from(self.id)
    }

    /// Every declared newtype `(name, info)` this module can see.
    pub fn newtype_entries(&self) -> Vec<(String, &'a NewtypeInfo)> {
        self.env.newtype_entries_from(self.id).collect()
    }

    /// Every instance `(ty_key, info)` of `class` this module can see.
    pub fn instances_of(&self, class: &str) -> Vec<(String, InstanceInfo)> {
        self.env.instances_of(class, self.id)
    }

    /// The value declaration `name` denotes here, with its module.
    pub fn value_decl(&self, name: &str) -> Option<(ModuleId, &Decl)> {
        self.env.value_decl(name, self.id)
    }

    /// The inferred type of the expression at `span`, as this module typed it.
    pub fn value_ty_at(&self, span: (usize, usize)) -> Option<&'a ValueTy> {
        self.env.value_ty_at(span, self.id)
    }

    /// The declared newtype `name` denotes here, if it is one.
    pub fn newtype_of(&self, name: &str) -> Option<&'a NewtypeInfo> {
        self.env.newtype_of(name, self.id)
    }

    /// Whether `name` is a declared type here.
    pub fn is_declared_type(&self, name: &str) -> bool {
        self.env.is_declared_type(name, self.id)
    }

    /// Whether `name` is a declared constructor here.
    pub fn is_constructor(&self, name: &str) -> bool {
        self.env.is_constructor(name, self.id)
    }
}

/// The compile-time type environment: aliases, newtypes, data-type shapes, and
/// the typeclass/instance dictionary.
///
/// Built once during inference and carried to lowering so both phases resolve
/// type names identically (no order dependence, no duplicated resolution).
#[derive(Debug, Clone, Default)]
pub struct TypeEnv {
    /// Every TYPE-space name, with ONE entry per module that declares it.
    ///
    /// This is the single table a type name resolves through. Two entries with
    /// the same `module` are a duplicate declaration (an error); two entries
    /// from different modules are a collision, which is reported at the USE
    /// (measured on GHC 9.10.3: the declaration is legal, `Ambiguous occurrence`
    /// comes when the name is used).
    ///
    /// The per-kind tables below (`data_types`, `newtypes`, `type_aliases`, …)
    /// are DERIVED views kept for the queries that read them; each is written
    /// only by [`TypeEnv::bind`], so they cannot disagree with this table.

    /// The module currently being registered. Advanced by
    /// [`TypeEnv::begin_module`], which the registration paths call once per
    /// module so a binding records where it came from.
    /// The id the LAST `begin_named_module` handed out. An allocator, never a
    /// statement about which module is being compiled: a module is a parameter.
    ///
    /// Starts at `0` (`TypeEnv` derives `Default`), which is why the first real
    /// module is **1** and no module ever has id 0 — see [`ModuleId`]'s
    /// numbering note. `0` therefore means "no module", and a query made from
    /// it walks an empty import chain.
    next_module: ModuleId,
    /// The compiler-supplied modules for this environment's mode: the unified
    /// registry (names, sources, visibility, implicit-`Prelude` policy).
    pub(crate) builtin_modules: Vec<crate::types::registry::BuiltinModule>,
    /// Every module this environment knows, by id: `id → name`.
    ///
    /// A MODULE is the unit of declaration and of shadowing, and the PRELUDE
    /// is one — not a privileged source. GHC 9.10.3 measures this directly: a
    /// user `map` gives `Ambiguous occurrence 'map'`, listing `Prelude.map`
    /// and `Use5.map` as EQUALS, and the same holds for `IO` and for a user
    /// type colliding with an imported one. The declaration is accepted; only
    /// the USE is ambiguous.
    ///
    /// So this table exists to name a module in a diagnostic — the resolver's
    /// ambiguity report has to say WHICH two modules collided. Nothing in the
    /// resolver treats an entry differently for being the prelude: that is the
    /// whole point.
    pub module_names: std::collections::HashMap<ModuleId, String>,
    /// One entry per module: THE OWNERSHIP of declarations.
    ///
    /// Written in parallel with `bindings` until every reader has moved over;
    /// after that the flat tables are deleted and this is the only store.
    pub symbols: std::collections::HashMap<ModuleId, ModuleSymbols>,
    /// Every module's identity and imports, by id.
    ///
    /// The registry resolution reads (`TypeEnv::resolve`). `module_names` stays
    /// as the diagnostic spelling; this carries what resolution needs.
    pub modules: std::collections::HashMap<ModuleId, ModuleInfo>,
    /// Names of the modules already imported into this environment.
    ///
    /// Registering a module twice is NOT idempotent: the second pass re-adds
    /// every instance and prefix, which silently changes superclass derivation
    /// (measured: one test failed when `lazy-prelude` was registered twice).
    /// The set makes a repeat import a no-op instead.
    pub(crate) imported_modules: std::collections::HashSet<String>,
    /// Predefined scalar/primitive types, in registration order: the ONE table
    /// that says `Int`, `Double`, `Bool`, `String`, `Buffer` and `()` are types.
    /// Seeded once by [`TypeEnv::with_builtins`] and extended by
    /// [`TypeEnv::register_scalar`], so no other code needs a list of scalar
    /// names (the defect this table exists to remove).
    ///
    /// Order is significant only for the reverse lookup
    /// ([`TypeEnv::scalar_name_of`]): a later registration for the same value
    /// type renames it.

    /// Type synonyms (alias name → the type expression it stands for).
    ///
    /// The target stays UNRESOLVED on purpose: a synonym may name a type
    /// declared later, and resolving one needs the whole [`TypeEnv`]
    /// ([`TypeEnv::vty_of_name`] / [`TypeEnv::vty_of_expr`]). Haskell 2010
    /// §4.1.2 allows any type on the right, so the target is a full expression
    /// — `type Rational = Ratio Integer` is a constructor application.

    /// Newtype wrappers (wrapper name → its parameters, constructor and field).

    /// Constructor name → wrapper name, for `newtype` declarations.
    ///
    /// A `data` constructor is found by scanning `data_types`; a newtype's
    /// constructor is now a SEPARATE name (`newtype Box a = Box a`, or even
    /// `newtype N a = MkN a`), so the lookup needs its own index rather than
    /// assuming the constructor is spelled like the type.

    /// Builtin type constructors: name → value arity. `List a` has arity 1,
    /// `Map k v` arity 2. Open collections carry no capacity.

    /// The buffer type CONSTRUCTORS (`FixedBuffer`, `Tape`). A buffer value type
    /// is the ordinary application of one of these to its element; this table
    /// says which NAMES may appear as a buffer constructor in a signature, so
    /// the FFI classifier and the instance-key test ask the registry instead of
    /// keeping a spelling list. Seeded by [`TypeEnv::with_builtins`].
    pub buffer_ctors: std::collections::HashSet<String>,
    /// DECLARED types that carry type parameters: name → number of type
    /// parameters (`data Box a` → 1, `data Opt a = …` → 1). A monomorphic
    /// declaration has no entry and answers arity `0` through
    /// [`Self::type_ctor_arity`]'s `data_types` fallback.
    ///
    /// Feeds [`Self::type_ctor_arity`], the ONE arity answer, which projects
    /// the kind a constructor has ([`Self::kind_of`]). It is therefore part of
    /// a name's KIND, not a representation choice: a parameterized sum records
    /// its parameters here exactly like a parameterized record.

    /// Foreign function declarations: name → declared `TypeExpr` signature.
    /// The language-side contract for Rust-implemented builtins (SP-3a FFI layer).
    /// Built-in polymorphic function signatures carried by the environment
    /// (`runST : (forall s. ST s a) -> a`). Distinct from [`Self::foreign_sigs`]
    /// (the FFI signature conversion rejects `forall`) and from typeclass
    /// methods (these are ordinary functions, not instance-dispatched): a
    /// `forall`-bound argument makes the callee's application rank-N.

    /// Names the COMPILER seeds — not module declarations.
    ///
    /// Ownerless and globally visible, therefore shadowable: a module declaring
    /// the same name wins outright, and there is no ambiguity because a
    /// capability is not an entity. See [`Capability`] and [`Resolution`].

    /// Ordinary function definitions declared by the prelude (`gcd`,
    /// `fromIntegral`, the array surface, …). Unlike
    /// typeclasses/instances/foreign decls, these are plain `Decl::Eval`s, so
    /// they are visible to inference as top-level definitions.
    ///
    /// **They are kept apart from the user's decls only to apply the shadowing
    /// rule: a user definition of
    /// the same name replaces the Prelude's.
    ///
    /// **Measured**: the Prelude is ORDINARY code — it passes the same §4.1.3
    /// context check as user code, and removing its privilege changed no test.
    /// So the separation buys nothing a `compiler_owned` flag on `Decl` would not
    /// buy, and it costs:
    /// - a second `Ctx` (a full field-by-field copy) to type the Prelude on its
    ///   own pass;
    /// - a shadowing rule that applies to the declaration list but NOT to a
    ///   name-keyed registry, which is filled from BOTH sources;
    /// - a real defect: a user `gcd a b = 99` shadows the Prelude `gcd` in the
    ///   decl list while `constrained_sigs` keeps the Prelude signature, so
    ///   lowering read a signature off a node that carries none and panicked.
    ///
    /// Merging the two lists into one, with `compiler_owned` on the `Decl`, would
    /// delete all three costs and fix that defect at its source.
    /// Class-constrained definitions (`mk :: Ix i => …`), keyed by name.
    ///
    /// Their bodies ARE type-checked once, at load, under the GIVEN constraints
    /// (design §3.0): the class variable is assumed, so a method call inside the
    /// body resolves against the abstract dictionary and its witness is recorded
    /// in [`TypedModule::dict_selections`]. The registry itself is lowering's
    /// transitional dispatch table: each call site still specializes the body
    /// with the concrete class-variable type (see [`ConstrainedDef`]).
    ///
    /// [`TypedModule::dict_selections`]:
    ///     crate::types::infer::TypedModule::dict_selections
    /// The NAME TABLE every [`Symbol`] in this environment indexes into.
    ///
    /// The table is per-compilation, not global (see
    /// [`crate::types::symbol`]): an embeddable language must not let one
    /// program's names change another's, and must release them when it is done.
    /// [`intern`](Self::intern) is the ONLY entry point, so every `Symbol` a
    /// compiled type carries came from this table.
    pub names: crate::types::symbol::Interner,
}

/// The single language prelude, declared in rill-lang itself and registered by
/// [`TypeEnv::with_builtins`]. Users never redeclare it but may add their own
/// instances. `instance Monad T` auto-derives `Applicative T` and
/// `Functor T` (see [`TypeEnv::derive_superclass_instances`]).
///
/// One text, one parse unit: there is no separate "category" / "signal" /
/// "standard" prelude. A buffer is an ordinary value; `Buffer` is an ordinary
/// type class next to `Functor`/`Monad`/`Monoid`.
/// The compiler's OWN module of unboxed primitives — the analog of GHC's
/// `ghc-prim:GHC.Prim` plus the representation wrappers of `GHC.Types` /
/// `GHC.Num.Integer`.
///
/// It is NOT a language module: Haskell 2010 (report §2.2) makes `#` an ordinary
/// symbol character — measured, `x# = 1` is a GHC parse error without
/// `MagicHash` — so NO text the language reads spells `Int#`. The primitive
/// names are values the compiler BUILDS; their shapes live in
/// [`crate::types::compiler::Compiler::shapes`].
///
/// Measured on GHC 9.10.3, three facts this module mirrors:
///
/// 1. the payload types are UNLIFTED (`:kind Int#` → `TYPE IntRep`,
///    `:kind Double#` → `TYPE DoubleRep`, `:kind ByteArray#` → `UnliftedType`)
///    but an ARROW over them is lifted (`:kind (Int# -> Int#)` → `*`);
/// 2. `Integer`'s representation is `IS Int# | IP ByteArray# | IN ByteArray#`,
///    and a program does not see it: `IS` is not importable under that name and
///    `I#` needs `import GHC.Types`;
/// 3. the wrapper constructors (`I#`, `D#`) are declared beside the payload
///    type, not in the Prelude.
///
/// THE PRELUDE, section by section.
///
/// Haskell 2010 §9's reference implementation, split into the sections its own
/// banners already mark. The concatenation is a `const`, so `Source::Embedded`
/// keeps its `&'static str`: a section can be edited without touching a single
/// raw-string boundary — MEASURED: a whole-text constant made one edit silently
/// swallow the following declarations THREE times in one session, because
/// `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_BASE: &[&str] = &[
    PRELUDE_FOLDABLE_IMPORT,
    PRELUDE_LIST,
    PRELUDE_BOOL,
    PRELUDE_ORDERING,
    PRELUDE_RATIO,
    PRELUDE_ENUM,
    PRELUDE_BUFFER,
    PRELUDE_EQ_ORD,
    PRELUDE_LIBRARY,
    PRELUDE_INTEGER,
    PRELUDE_TUPLE,
];

/// §9's Prelude for a given mode.
///
/// ONE module, whose CONTENT depends on the evaluation policy — not two modules
/// and not an exemption from the recursion check.
///
/// `Mode::Realtime` is a rill EXTENSION (Haskell 2010 has no such policy): its
/// contract bans recursion outright, so the four §9 functions that cannot be
/// written without it (`from`, `take`, `drop`, `reverse`) are ABSENT from a
/// Strict Prelude — the "shortened Prelude" the extension implies.
///
/// `Mode::Complete` is Haskell 2010 proper, so it carries ALL of §9 — and its
/// recursive definitions are subject to the SAME `check_recursion` every other
/// definition is. Before this split they lived in a second module (`RLC.lazy`)
/// that the checker exempted by construction: a PRELUDE definition was excused
/// from the ban the rest of the language enforces, which is a defect in its own
/// right and is what this shape removes.
pub(crate) const fn prelude_sections(mode: Mode) -> &'static [&'static str] {
    match mode {
        // COMPLETE §9 for both eager policies: `RelaxedRT` allows recursion, so
        // the recursive Prelude functions (`from`, `take`, `drop`, `reverse`)
        // ARE expressible there. What `RelaxedRT` does not have is LAZINESS —
        // that is `lazy_calls`, not this table.
        Mode::Realtime => PRELUDE_BASE,
        Mode::RelaxedRT | Mode::Complete => PRELUDE_COMPLETE,
    }
}

/// --  --- the `Data.Foldable` import ------------------------------------------
///
/// GHC's `Prelude` re-exports a SUBSET of `Data.Foldable`: `foldMap`, `foldr`,
/// `foldl`, `foldl'`, `foldr1`, `foldl1`, `null`, `length`, `elem`, `maximum`,
/// `minimum`, `sum`, `product` resolve with no import, while `toList`, `fold`,
/// `foldMap'` and `foldr'` are `Variable not in scope` (MEASURED on 9.10.3).
///
/// The class and its instances live in `Data.Foldable` (see `DATA_FOLDABLE`);
/// this section is the IMPORT that makes the list-shaped half reachable from
/// every program, exactly as GHC's Prelude does. A selective import (§5.2) is
/// what keeps the four module-only names out.
pub(crate) const PRELUDE_FOLDABLE_IMPORT: &str = r#"
--  THE PRELUDE'S SURFACE, WRITTEN AS §5.2 WRITES IT.
--
--  The Prelude is a FAÇADE: it declares a handful of names itself and hands on
--  what lives in the layers below, exactly as GHC's `Prelude` does. Both halves
--  of §5.2's list are used here, and neither is a convenience:
--
--    * form 3 (`module RLC.Classes`) is the CLASS LAYER entire — `Eq`, `Ord`,
--      `Num`, `Functor`, `Monad`, `Show`, `Enum`, `Monoid`, their operator
--      methods, and the data types that layer declares (`Bool`, `Maybe`,
--      `Either`, `Ordering`, `Ratio`). Writing the 100-odd names out by hand
--      would also lose the fact that each ARRIVES WITH ITS CLASS.
--    * form 2 (`Foldable(foldMap, …)`) is the class with ITS OWN method list —
--      GHC's `Prelude` exports a SUBSET of `Foldable`'s methods (MEASURED on
--      9.10.3: `length`/`sum`/`elem`/`null`/`maximum`/`minimum`/`product`/
--      `foldMap`/`foldr`/`foldl`/`foldl'`/`foldr1`/`foldl1` resolve with no
--      import, while `toList`/`fold`/`foldMap'`/`foldr'` are `not in scope` and
--      need `import Data.Foldable`). A flat name list cannot state "the class,
--      with these of its methods"; this form can, and it is the same form the
--      `import` specification has always supported.
--
--  The rest of the Prelude's surface — `%`, `&&`, `++`, `fst`, `snd`, `id`,
--  `flip`, `const`, `otherwise`, the `Show` helpers, `Buffer`/`Tape`/`World`/
--  `TVar`/`InputStream`/`OutputStream` — it DECLARES itself, and §5.2 exports
--  those automatically because the header states no list of them.
--
--  WHY THE HEADER IS NOT `module Prelude (…)` WITH EVERY NAME IN IT: §5.2
module Prelude (
    module RLC.Classes,
    Foldable(foldMap, foldr, foldl, foldl', foldr1, foldl1, null, length, elem, maximum, minimum, sum, product),
    --  §9.1 `PreludeList`. §5.2 makes a written export list the ONLY surface
    --  ("values DEFINED are exported, but NOT those imported"), so every list
    --  operation the Prelude declares is named here.
    (++), map, filter, concatMap, concat, head, tail, last, init, null, length,
    (!!), reverse, take, drop, splitAt, takeWhile, dropWhile, span, break,
    foldr, foldr1, foldl1, and, or, any, all, elem, notElem,
    scanl, scanr, scanl1, scanr1,
    iterate, repeat, replicate, cycle, zip, zip3, zipWith, zipWith3, unzip, unzip3,
    words, unwords, lines, unlines, lookup, maybe, either, curry, uncurry, until,
    asTypeOf, (.), ($), ($!), print,
    --  State-threading library (ST/STM/IO and streams): ordinary Prelude
    --  definitions over the hidden state-taking leaf builtins.
    runST, runSTArray,
    newSTRef, readSTRef, writeSTRef, modifySTRef,
    newArrayFlat, readArrayFlat, writeArrayFlat, modifyArrayFlat,
    getBounds, getElems, newArrayFromListFlat,
    newBuffer, bufferFillInPlace,
    atomically, retry, orElse, forkIO,
    newTVar, readTVar, writeTVar,
    fromList, toList, outputToList, writeList, chunkList, chunkListWith,
    concatLists, listOutputStream,
    write, read, atEOF, unRead, peek, connect,
    makeInputStream, makeOutputStream,
    writeTo, connectTo, supply, supplyTo,
    appendInputStream, concatInputStreams,
    nullInput, nullOutput, lockingInputStream, lockingOutputStream,
    stdout, stderr, stdin
) where
import RLC.base;
import RLC.Internal.ST;
import RLC.Classes;
import Data.Foldable;
--  A CLASS WITH ITS OWN METHOD SUBSET (§5.2 form 2), stated as an IMPORT SPEC
--  exactly where §5.3.1 states it. The methods named here are the ones GHC's
--  `Prelude` re-exports (the measurement above); the four it withholds —
--  `toList`, `fold`, `foldMap'`, `foldr'` — stay reachable through
--  `import Data.Foldable` and nowhere else.
import Data.Foldable (Foldable(foldMap, foldr, foldl, foldl', foldr1, foldl1, null, length, elem, maximum, minimum, sum, product));
"#;

/// `PRELUDE_BASE` plus the recursive half, for the one mode that may run it.

/// THE ENTITIES §9.1's EXPORT LIST NAMES THAT THE PRELUDE DOES NOT DECLARE.
///
/// §9.1 opens with its own export list:
///
///     module Prelude (
///         Bool(..), Maybe(..), Either(..), Ordering(..),
///         Char, String, Int, Integer, Float, Double, Rational, IO,
///         Eq(..), Ord(..), …) where
///
/// — and it says of the built-in SYNTAX types (lists, tuples, `()`) that they
/// "cannot legally appear in an export list" but are exported in effect, with
/// §3.7/§3.8 giving their constructors.
///
/// `Bool`/`Maybe`/`Either`/`Ordering` and every CLASS reach a program through
/// `module RLC.Classes` (§5.2 form 3), which is where they are declared. What is
/// left is the vocabulary `Compiler` declares and §9.1 names anyway — the
/// scalar types, `IO`, the tuples, the list type and its constructor — plus
/// `()`.
///
/// THIS IS NOT A WORKAROUND FOR A MISSING MECHANISM. The mechanism exists and
/// is what carries everything else: an omitted list exports exactly what the
/// module DECLARES (§5.2), a written list names what it says, and a written
/// `T(..)`/`T(m1, …)` brings the members with it. The names below are not
/// declarations of the Prelude, so a written list is the ONLY way §9.1's own
/// surface can name them — which is precisely why §9.1 writes one.
const PRELUDE_LANGUAGE_EXPORTS: &[&str] = &[
    "Char", "String", "Int", "Integer", "Double", "Rational", "IO", "()",
    // §3.7: the list type and its two constructors. `[]` and `:` are ordinary
    // names in this implementation, so they can be listed like any other.
    "[]", ":",
];

/// The tuple names §3.8 gives a program: `(a,b)` and `(,) a b` are the same
/// value, so BOTH the type and the constructor are exported — a tuple literal
/// lowers to the constructor, and a `(a,b)` pattern names it too.
fn prelude_tuple_exports() -> Vec<String> {
    let mut out = Vec::new();
    for arity in 2..=crate::types::ty::TUPLE_MAX_ARITY {
        out.push(crate::types::ty::tuple_name(arity));
        out.push(crate::types::ty::tuple_ctor_name(arity));
    }
    out
}

const PRELUDE_COMPLETE: &[&str] = &[
    PRELUDE_FOLDABLE_IMPORT,
    PRELUDE_LIST,
    PRELUDE_BOOL,
    PRELUDE_ORDERING,
    PRELUDE_RATIO,
    PRELUDE_ENUM,
    PRELUDE_BUFFER,
    PRELUDE_EQ_ORD,
    PRELUDE_LIBRARY,
    PRELUDE_INTEGER,
    PRELUDE_TUPLE,
    PRELUDE_RECURSIVE,
];

/// --  --- Bool ----------------------------------------------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_BOOL: &str = r#"
--  --- Bool ----------------------------------------------------------------
--  Haskell 2010 §4.1.1 declares the boolean type as an ordinary data type
--  with two nullary constructors:
--
--      data Bool = False | True
--
--  Declaration order fixes the constructor tags: `False` is tag 0 and `True`
--  is tag 1. There is nothing else special about it — `Bool` is
--  `Data("Bool", [])` and a boolean value is `Sum(tag, [])`, exactly like
--  `Maybe`/`Either`. `if`, `&&` and `||` all work through that representation.

--  --- Maybe and Either -----------------------------------------------------
--
--  §6.1.8 gives both declarations verbatim, WITH their `deriving` clauses:
--
--      data Maybe  a   = Nothing | Just a      deriving (Eq, Ord, Read, Show)
--      data Either a b = Left a  | Right b     deriving (Eq, Ord, Read, Show)
--
--  They are written HERE, in the Prelude's own text, and not assembled in
--  `Compiler::shapes`. Two things follow, and both are requirements:
--
--  * CONSTRUCTOR ORDER is the Report's. `Nothing` is tag 0 and `Just` tag 1 —
--    the opposite of the order `shapes` used. The runtime reads a `Maybe` by
--    TAG (`write`, `read`, `makeInputStream`), so the consumer of that order is
--    the interpreter, not this text;
--  * §9.1 exports `Maybe(Nothing, Just)` and `Either(Left, Right)` WITH their
--    constructors. A declaration written here brings its constructors into the
--    module's own export list (§5.2: no list means "all values … defined in the
--    module"), which is what makes `Just`/`Nothing`/`Left`/`Right` visible to a
--    program. Assembled in Rust they were declared by `Compiler` and reachable
--    only through its shape, so `resolve("Just", Value)` answered `Unknown`
--    while `data_of("Maybe")` still exposed the constructor — two mechanisms
--    disagreeing about one name.
"#;

/// --  --- Lists (Haskell 2010 §9.1 `PreludeList`) -----------------------------
///
/// The standard list operations, written IN THE LANGUAGE. `[:]` / `[]` are the
/// type's constructors (§3.7), `(++)` and friends are ordinary recursive
/// definitions over the spine, and the higher-order ones apply their argument
/// one constructor at a time. There is no runtime collection primitive here:
/// every operation is expressible once recursion and closures work.
pub(crate) const PRELUDE_LIST: &str = r#"
--  --- Lists (Haskell 2010 §9.1 PreludeList) --------------------------------
--  The standard list operations, written IN THE LANGUAGE. `:` and `[]` are the
--  type's constructors (§3.7); every operation below is an ordinary recursive
--  function over the spine, and the higher-order ones apply their argument one
--  constructor at a time. There is no runtime collection primitive: these are
--  expressible once recursion and closures work. `String` is `[Char]` (§6.1.2),
--  so the string functions are list functions like any other.
--
--  `length`/`null`/`foldl`/`foldr`/`elem`/`sum`/`product`/`maximum`/`minimum`
--  are `Data.Foldable`'s methods here (GHC's Prelude re-exports them), so they
--  are not redefined in this section.
--  `take`/`drop`/`reverse` and `from` are defined in PRELUDE_RECURSIVE below
--  (the lazy half of the Prelude); everything else in the Report's §9.1
--  `PreludeList` is here.

--  `(++) :: [a] -> [a] -> [a]`
(++) :: [a] -> [a] -> [a];
(++) [] ys = ys;
(++) (x : xs) ys = x : (xs ++ ys);

--  `map :: (a -> b) -> [a] -> [b]`
map :: (a -> b) -> [a] -> [b];
map f xs = case xs of { [] -> []; (x : xs) -> f x : map f xs };

--  `filter :: (a -> Bool) -> [a] -> [a]`
filter :: (a -> Bool) -> [a] -> [a];
filter p xs = case xs of { [] -> []; (x : xs) -> if p x then x : filter p xs else filter p xs };

--  `concatMap :: (a -> [b]) -> [a] -> [b]`
concatMap :: (a -> [b]) -> [a] -> [b];
concatMap f xs = case xs of { [] -> []; (x : xs) -> f x ++ concatMap f xs };

--  `concat :: [[a]] -> [a]`
concat :: [[a]] -> [a];
concat xs = concatMap (\x -> x) xs;

--  `head :: [a] -> a` — partial: an empty list is an error (§9.1).
head :: [a] -> a;
head xs = case xs of { [] -> error "Prelude.head: empty list"; (x : _) -> x };

--  `tail :: [a] -> [a]` — partial: an empty list is an error (§9.1).
tail :: [a] -> [a];
tail xs = case xs of { [] -> error "Prelude.tail: empty list"; (_ : xs) -> xs };

--  `last :: [a] -> a`, `init :: [a] -> [a]`
last :: [a] -> a;
last xs = case xs of { [] -> error "Prelude.last: empty list"; (x : []) -> x; (_ : xs) -> last xs };
init :: [a] -> [a];
init xs = case xs of { [] -> error "Prelude.init: empty list"; (_ : []) -> []; (x : xs) -> x : init xs };

--  `(!!) :: [a] -> Int -> a`
(!!) :: [a] -> Int -> a;
(!!) xs n = if n <= 0 then head xs else (!!) (tail xs) (n - 1);

--  `and`, `or`, `any`, `all`, `notElem`
and :: [Bool] -> Bool;
and xs = case xs of { [] -> True; (x : xs) -> x && and xs };
or :: [Bool] -> Bool;
or xs = case xs of { [] -> False; (x : xs) -> x || or xs };
any :: (a -> Bool) -> [a] -> Bool;
any p xs = case xs of { [] -> False; (x : xs) -> p x || any p xs };
all :: (a -> Bool) -> [a] -> Bool;
all p xs = case xs of { [] -> True; (x : xs) -> p x && all p xs };
notElem :: Eq a => a -> [a] -> Bool;
notElem x xs = case xs of { [] -> True; (y : ys) -> if x == y then False else notElem x ys };

--  `scanl`, `scanr`, `scanl1`, `scanr1`
scanl :: (b -> a -> b) -> b -> [a] -> [b];
scanl f z xs = z : case xs of { [] -> []; (x : xs) -> scanl f (f z x) xs };
scanr :: (a -> b -> b) -> b -> [a] -> [b];
scanr f z xs = case xs of { [] -> [z]; (x : xs) -> case scanr f z xs of { ys -> f x (head ys) : ys } };
scanl1 :: (a -> a -> a) -> [a] -> [a];
scanl1 f xs = case xs of { [] -> []; (x : xs) -> scanl f x xs };
scanr1 :: (a -> a -> a) -> [a] -> [a];
scanr1 f xs = case xs of { [] -> []; (x : xs) -> case scanr1 f xs of { [] -> [x]; ys -> f x (head ys) : ys } };

--  `iterate`, `repeat`, `replicate`, `cycle`
iterate :: (a -> a) -> a -> [a];
iterate f x = x : iterate f (f x);
repeat :: a -> [a];
repeat x = x : repeat x;
replicate :: Int -> a -> [a];
replicate n x = if n <= 0 then [] else x : replicate (n - 1) x;
cycle :: [a] -> [a];
cycle xs = xs ++ cycle xs;

--  `splitAt`, `takeWhile`, `dropWhile`, `span`, `break`
splitAt :: Int -> [a] -> ([a], [a]);
splitAt n xs = if n <= 0 then ([], xs) else case xs of { [] -> ([], []); (x : xs) -> case splitAt (n - 1) xs of { (ys, zs) -> (x : ys, zs) } };
takeWhile :: (a -> Bool) -> [a] -> [a];
takeWhile p xs = case xs of { [] -> []; (x : xs) -> if p x then x : takeWhile p xs else [] };
dropWhile :: (a -> Bool) -> [a] -> [a];
dropWhile p xs = case xs of { [] -> []; (x : xs) -> if p x then dropWhile p xs else xs };
span :: (a -> Bool) -> [a] -> ([a], [a]);
span p xs = (takeWhile p xs, dropWhile p xs);
break :: (a -> Bool) -> [a] -> ([a], [a]);
break p xs = span (\x -> not (p x)) xs;

--  `zip`, `zip3`, `zipWith`, `zipWith3`, `unzip`, `unzip3`
zip :: [a] -> [b] -> [(a, b)];
zip xs ys = case xs of { [] -> []; (x : xs) -> case ys of { [] -> []; (y : ys) -> (x, y) : zip xs ys } };
zip3 :: [a] -> [b] -> [c] -> [(a, b, c)];
zip3 xs ys zs = case xs of { [] -> []; (x : xs) -> case ys of { [] -> []; (y : ys) -> case zs of { [] -> []; (z : zs) -> (x, y, z) : zip3 xs ys zs } } };
zipWith :: (a -> b -> c) -> [a] -> [b] -> [c];
zipWith f xs ys = case xs of { [] -> []; (x : xs) -> case ys of { [] -> []; (y : ys) -> f x y : zipWith f xs ys } };
zipWith3 :: (a -> b -> c -> d) -> [a] -> [b] -> [c] -> [d];
zipWith3 f xs ys zs = case xs of { [] -> []; (x : xs) -> case ys of { [] -> []; (y : ys) -> case zs of { [] -> []; (z : zs) -> f x y z : zipWith3 f xs ys zs } } };
unzip :: [(a, b)] -> ([a], [b]);
unzip xs = (map fst xs, map snd xs);
unzip3 :: [(a, b, c)] -> ([a], [b], [c]);
unzip3 xs = (map (\t -> case t of { (a, b, c) -> a }) xs, map (\t -> case t of { (a, b, c) -> b }) xs, map (\t -> case t of { (a, b, c) -> c }) xs);

--  `words`, `unwords`, `lines`, `unlines`
words :: String -> [String];
words s = case s of { [] -> []; _ -> case break (\c -> c == ' ') (dropWhile (\c -> c == ' ') s) of { (w, rest) -> w : words rest } };
unwords :: [String] -> String;
unwords ws = case ws of { [] -> []; (w : []) -> w; (w : ws) -> w ++ (' ' : unwords ws) };
lines :: String -> [String];
lines s = case s of { [] -> []; _ -> case break (\c -> c == '\n') s of { (l, rest) -> l : case rest of { [] -> []; (_ : rest) -> lines rest } } };
unlines :: [String] -> String;
unlines ls = concatMap (\l -> l ++ "\n") ls;

--  `lookup`, `maybe`, `either`, `curry`, `uncurry`, `until`, `asTypeOf`, `(.)`, `($)`, `($!)`
lookup :: Eq a => a -> [(a, b)] -> Maybe b;
lookup k xs = case xs of { [] -> Nothing; (p : ps) -> case p of { (x, y) -> if x == k then Just y else lookup k ps } };
maybe :: b -> (a -> b) -> Maybe a -> b;
maybe d f m = case m of { Nothing -> d; Just x -> f x };
either :: (a -> c) -> (b -> c) -> Either a b -> c;
either f g e = case e of { Left x -> f x; Right y -> g y };
curry :: ((a, b) -> c) -> a -> b -> c;
curry f x y = f (x, y);
uncurry :: (a -> b -> c) -> (a, b) -> c;
uncurry f p = case p of { (x, y) -> f x y };
until :: (a -> Bool) -> (a -> a) -> a -> a;
until p f x = if p x then x else until p f (f x);
asTypeOf :: a -> a -> a;
asTypeOf x _ = x;
(.) :: (b -> c) -> (a -> b) -> a -> c;
(.) f g x = f (g x);
($) :: (a -> b) -> a -> b;
($) f x = f x;
($!) :: (a -> b) -> a -> b;
($!) f x = f x;
"#;

/// --  --- Ordering -------------------------------------------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_ORDERING: &str = r#"
--  --- Ordering -------------------------------------------------------------
--  Haskell 2010 §6.3.3 declares `data Ordering = LT | EQ | GT` and makes it
--  the result of `compare`. It is an ordinary data type here for the same
--  reason `Bool` is: three nullary constructors, values are `Sum(tag, [])`.
--
--  The tag order IS the order: `LT` is tag 0, `EQ` tag 1, `GT` tag 2, which is
--  what `derive_eq_ord`'s structural comparison reports and what GHC's
--  `instance Ord Ordering` gives (`LT < EQ`, `compare EQ GT == LT`).
--
--  `Ordering` and its three constructors reach a program through the Prelude's
--  `module RLC.Classes` entry (§5.2 form 3), which exports this module's
--  declarations with their constructors; `compare` answers `Ordering`.

--  `type String = [Char]` — Haskell 2010 §6.1.2. A SYNONYM, not a type of its
--  own: every `String` in this file denotes the list of `Char`, and the registry
--  resolves it through the ordinary alias path. `Char` itself is
--  `data Char = C# Char#`, declared as a compiler SHAPE (its payload is
--  unlifted), so only the synonym belongs here.

--  `data () = ()` is a SHAPE in `Compiler::shapes` (the compiler's own
--  signatures spell `ST s ()`, and `Compiler` loads first). Its INSTANCES
--  belong here, like every other type's: `()` is an ordinary declared type, so
--  `show ()` and `() == ()` are ordinary instances, not compiler primitives.
--  Haskell 2010 §6.1.5 additionally derives `Ord`, `Bounded`, `Enum` and `Read`;
--  see the note beside those instances below.
instance Show () where { show u = "()" };
instance Eq () where {
    (==) u v = True;
    (/=) u v = False;
};
--  `()` needs NO ordering primitive: it has one constructor with no fields, so
--  two units are never less. Written as a constant for the same reason
--  `show ()` is an equation.
instance Ord () where { compare u v = EQ; };

--  The two boolean operators, written as the Report's equations (§6.1.4/§6.1.5
--  in the Haskell Prelude). Their short-circuiting is NOT a special mechanism:
--  `False && _` simply ignores its second argument, and rill already evaluates
--  arguments lazily, so `False && loop 1.0` is `False`.
(&&) True  y = y;
(&&) False _ = False;
(||) True  _ = True;
(||) False y = y;

--  `Applicative`: the method NAMES are the operator spellings GHC 9.10.3 uses,
--  so `(<*>) f x`, `f <*> x` and a section all denote the same method — the
--  rule `Num`'s `(+)` already follows. `(*>)` and `(<*)` are `infixl 4` and have
--  DEFAULTS, so an instance needs only `pure` and `(<*>)`.
--  Haskell 2010 §6.3.6 declares `(>>=)` and `return`; there is NO `bind` in the
--  Report (GHC 9.10.3: `:t bind` is `Variable not in scope: bind`). `(>>)` is
--  ALSO a method — modern `base` defaults it to `m *> k` — so an instance that
--  defines only `(>>=)` inherits both it and `return`.


--  Equality and ordering. Haskell 2010: `class Eq a` with `==`/`/=`, and
--  `class Eq a => Ord a` with `compare`/`<`/`<=`/`>`/`>=`/`min`/`max`. The
--  operator spellings ARE the method names, so an infix `a == b` and a bare
--  `(==)` resolve to the same binding — that is what makes operators sugar
--  over methods.
--  Haskell 2010 §6.3.3, transcribed: `compare` returns `Ordering`, and every
--  other method is a DEFAULT that MATCHES ON THE CONSTRUCTOR. That is the
--  Report's own definition (`x < y = case compare x y of LT -> True; _ ->
--  False`), and it is the only spelling that works: writing `compare x y < 0`
--  instead would resolve `<` to THIS class's `<` at the result type `Int`,
--  which is a self-call ("recursive class method", MEASURED; GHC rejects the
--  same program as `Ambiguous occurrence '<'`). A `case` on the constructor
--  never names another method, so an instance that supplies only `compare`
--  inherits all six remaining methods and the recursion cannot arise.
--
--  `data Ordering = LT | EQ | GT` is declared above, so the constructors are
--  ordinary nullary sums and the `case` is the same `BranchCtor` every other
--  data match uses.

--  The list renderer `Show [a]` uses, written IN THE LANGUAGE.
--
--  Haskell 2010 §6.1.2 gives `showList :: [a] -> ShowS`: `show` of a list is
--  `showList xs ""`, and `showList` puts the brackets and separators around the
--  ELEMENTS rendered by the element's own dictionary. That is a fold over
--  already-rendered text, which the language expresses directly — `fold` walks
--  the spine and `(++)` joins — so no kernel is needed.
--
--  MEASURED end to end through the real pipeline (both modes agree) :: --  `render (map show [1.0,2.0])` = `[1.0,2.0]`, `render (map show ["ab"])` =
--  `["ab"]`.
--
--  The separator decision is a `case` on the accumulator rather than
--  `acc == ""`: the empty string is matchable as the `[]` constructor, and
--  asking `Eq [Char]` here would make the renderer depend on an instance it has
--  no business requiring.
show_list_join acc s =
    case acc of { e -> case e of { [] -> s; _ -> e ++ ("," ++ s) } };
--  OPEN DEFECT (recorded): this should be `foldl`, the `Foldable` method.
--  MEASURED: with `foldl`, EVERY `show` of a list fails — `[Int]`, `[[Int]]`,
--  `[(Int,Int)]`, `[String]`, `[Bool]`, `[Maybe Int]` all report `cannot
--  resolve method ``foldl`` of ``Foldable```. The element type is abstract here
--  (`showList :: [a] -> String`), and a class method inside a body typed at an
--  ABSTRACT parameter does not pick its instance even though the container's
--  head (`[]`) is known — which is exactly what GHC does with
--  `foldl $fFoldableList`. `foldlOverList` states the same fold with the list
--  in its SIGNATURE, so no instance has to be chosen; it is a workaround for
--  that defect, not the intended spelling.
show_list_render :: [String] -> String;
show_list_render xs = "[" ++ (foldl show_list_join "" xs ++ "]");

--  Haskell 2010 §6.3.3 / the Prelude: `class Show a where { showsPrec, show, … }`.
--  Only `show` is provided here: `showsPrec` and the `ShowS` type it returns
--  exist for PRECEDENCE-aware rendering of nested data, which enters with
--  derived instances for user types (none of rill's `Show` instances nest), so
--  the method list states what the runtime dispatches on.
--
--  The instances are THIN: each body is one reserved kernel, so the class
--  supplies the TYPE-directed dispatch and the kernel supplies the rendering.
--  That split is the whole point — before it, nine call sites named the type
--  in the function (`show_double`, `show_int`, …), and a generic function could
--  not show its argument at all.
--
--  `Show` is a STANDARD class in inference's defaulting set
--  (`types::infer`), so `show 1.0` resolves the literal by the Report's
--  `default (Integer, Double)` exactly as GHC does — measured, both answer
--  `"1.0"` with no annotation.
"#;

/// --  --- Rational numbers (`Data.Ratio`) ---------------------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_RATIO: &str = r#"
--  --- Rational numbers (`Data.Ratio`) ---------------------------------------
--  Haskell 2010 §9.5: `data Ratio a = a :% a`, with `type Rational = Ratio
--  Integer`. rill spells it as an ordinary parameterized RECORD, which is what
--  it is on the value side too — a `Ratio Integer` is an arena `Record` of two
--  `Integer` leaves.
--
--  Declared BEFORE the numeric classes because `Fractional`'s `fromRational ::
--  Rational -> a` (Haskell 2010 §6.4.1) names the type: a signature may only
--  mention names the environment has already registered, and the prelude's own
--  kind check enforces that.

--  Numeric tower (Report §9, verbatim).
--
--  `Num` carries ARITHMETIC ONLY: §9 declares `class (Eq a, Show a) => Num a`,
--  and GHC goes further — its `Num` has NO superclasses at all (measured:
--  `f :: Num a => a -> Bool; f x = x == x` and `g :: Num a => a -> String;
--  g x = show x` are BOTH rejected with `Could not deduce`). rill takes the
--  INTERSECTION of the two sources, because that is the only choice with no
--  "compiles in rill, rejected by GHC" direction: `Num` declares no
--  superclasses. Ordering lives on `Real`, one level UP, exactly as §9 has it.
--  `Real a` (Report §9) :: `class (Num a, Ord a) => Real a where toRational`.
--  This is the ONLY place `Ord` enters the numeric tower. `toRational` gives
--  the exact rational value of its argument, which is what `realToFrac` and
--  `Ratio`'s arithmetic are built on.
--  `Integral a` (Report §9) :: `class (Real a, Enum a) => Integral a`. It is the
--  meeting point of the numeric chain and the (independent) `Enum` branch, and
--  it is why `Ratio a` is a `RealFrac` rather than a bare `Num`: its arithmetic
--  normalises through `gcd`, which lives here.
--
--  The Report's "minimal complete definition" is `quotRem`/`toInteger`; rill
--  provides the four operators as KERNELS and does NOT declare `quotRem`/`divMod`
--  yet (they return a PAIR, which needs the class to name the tuple type — a
--  separate task). The four are independent methods here, and the Report's laws
--  `(x quot y)*y + (x rem y) == x` / `(x div y)*y + (x mod y) == x` hold by the
--  kernel implementation, measured against GHC 9.10.3:
--  `(-7) quot 2 = -3`, `(-7) rem 2 = -1`, `(-7) div 2 = -4`, `(-7) mod 2 = 1`.

"#;

/// --  --- `Enum` (Report §6.3.4) ------------------------------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_ENUM: &str = r#"
--  --- `Enum` (Report §6.3.4) ------------------------------------------------
--  A ROOT class with no superclasses, exactly as §9 declares it: `Enum` is a
--  SIBLING of `Eq`/`Ord`, not a step below them. It meets the numeric chain only
--  in `Integral a`, whose context is `(Real a, Enum a)`.
--
--  The five `enumFrom*` methods are the Report's DEFAULT definitions verbatim
--  (`succ = toEnum . (+1) . fromEnum`, `enumFrom x = map toEnum [fromEnum x ..]`),
--  so an instance need only provide `toEnum` and `fromEnum` — §9's "minimal
--  complete definition".

--  `Kleisli` and `class Arrow` are NOT in the Prelude (Haskell 2010 §9 declares
--  neither; GHC 9.10.3 answers `Not in scope` for both, and a program may
--  define its own `class Arrow` with no collision). They live in `Control.Arrow`,
--  which a program imports explicitly — the §14 arrangement `Data.Ix` uses.
"#;

/// --  --- Buffer values -------------------------------------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_BUFFER: &str = r#"
--  --- Buffer values -------------------------------------------------------
--  A buffer is an ordinary first-class VALUE, exactly like a scalar: there is no
--  separate "signal path" and no signal/value split. `Buffer` is an ordinary
--  type class; arithmetic over buffers comes from its instances (P3 of the
--  typeclass layer).
--  Primitive numeric instances. The bodies are the compiler's arithmetic
--  `Num`'s methods are METHODS: each instance has a BODY that calls one
--  `Compiler` declaration per operation. The declaration names the numeric
--  TRACK, which is the fact the runtime cannot recover — `Int` and `Integer`
--  are the same `Sum(tag 0, [IntHash …])`. An instance with an EMPTY body would
--  be a marker, and a marker has no method for the class to dispatch to.
instance Num Int where {
    (+) x y = __add_int x y;
    (-) x y = __sub_int x y;
    (*) x y = __mul_int x y;
    negate x = __negate_int x;
    abs x = __abs_int x;
    signum x = __signum_int x;
    fromInteger n = __from_integer_int n;
}
instance Num Integer where {
    (+) x y = __add_integer x y;
    (-) x y = __sub_integer x y;
    (*) x y = __mul_integer x y;
    negate x = __negate_integer x;
    abs x = __abs_integer x;
    signum x = __signum_integer x;
    fromInteger n = __from_integer_integer n;
}
instance Num Double where {
    (+) x y = __add_double x y;
    (-) x y = __sub_double x y;
    (*) x y = __mul_double x y;
    negate x = __negate_double x;
    abs x = __abs_double x;
    signum x = __signum_double x;
    fromInteger n = __from_integer_double n;
}
instance Fractional Double where {
    (/) x y = __div_double x y;
    recip x = __recip_double x;
    fromRational r = __from_rational_double r;
}

--  `Show` instances (Haskell 2010 §6.3.3: `Int`, `Integer`, `Float`, `Double`,
--  `Bool`, `Char`, `[a]`, `Maybe a`, …). Each body is ONE reserved kernel, so
--  the class dispatches on the TYPE and the kernel renders it — the shape that
--  makes `show` usable from a generic function, which the `show_double`-style
--  names could never be.
--
--  `show_string` is the deliberate divergence: the payload is UTF-8, so its
--  `show` keeps the text instead of escaping every non-ASCII character to
--  `\NNN` as GHC does. See the kernel's doc comment in `ir`.
"#;

/// --  ---- The scalar `Eq`/`Ord` instances, bodies in the language ----
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_EQ_ORD: &str = r#"
--  ---- The scalar `Eq`/`Ord` instances, bodies in the language ----
--
--  A type supplies `(==)` and `(<)`; EVERYTHING else — `(/=)`, `compare`,
--  `(<=)`, `(>)`, `(>=)`, `min`, `max` — is the class default. That is the
--  Report's arrangement, and it is why these bodies are one line each: the
--  primitive states WHICH comparison, and the class states the rest.
--
--  One instance per TYPE, because `Int` and `Integer` are the same runtime
--  shape at different ranges and `Double` is IEEE (`NaN /= NaN`), so the
--  DECLARATION is the only place the difference can be written.
instance Eq Int where { (==) x y = __eq_int x y; }
--  `compare` is the instance's ANCHOR (§6.3.2 allows `compare`, or `==` and
--  `<=`; NOT `(<)`). GHC builds `$ccompare` from the instance's own body and
--  derives `<`/`<=`/`>`/`>=` from it; a `(<)`-only instance makes GHC generate a
--  `$ccompare` that calls ITSELF (measured: loops, exit 124), because `(<)` is
--  not one of the two anchors the Report names.
instance Ord Int where { compare x y = if __lt_int x y then LT else if __lt_int y x then GT else EQ; }
instance Eq Integer where { (==) x y = __eq_integer x y; }
instance Ord Integer where { compare x y = if __lt_integer x y then LT else if __lt_integer y x then GT else EQ; }
instance Eq Double where { (==) x y = __eq_double x y; }
--  `Ord Double` IS A TOTAL ORDER, and that is a deliberate departure from
--  IEEE's partial one — measured on GHC 9.10.3 (`-XHaskell2010`): `compare nan
--  1.0`, `compare 1.0 nan` AND `compare nan nan` are ALL `GT`. The `==` arm is
--  what makes that work: NaN is neither less, nor greater, nor EQUAL to
--  anything (IEEE), so it falls through to `GT`. Spelling the last arm as plain
--  `EQ` (no `==` test) reported `compare nan nan` as `EQ`, contradicting both
--  GHC and §6.4.4.
instance Ord Double where {
    compare x y = if __lt_double x y then LT
                  else if __lt_double y x then GT
                  else if __eq_double x y then EQ
                  else GT;
}
instance Eq Char where { (==) x y = __eq_char x y; }
instance Ord Char where { compare x y = if __lt_char x y then LT else if __lt_char y x then GT else EQ; }

instance Show Int where { show x = __show_int x; }
instance Show Integer where { show x = __show_integer x; }
instance Show Double where { show x = __show_double x; }
--  `Show Bool` is TWO EQUATIONS, written in the language. It needs no
--  primitive: the constructor IS the value, so a `case` over the two spellings
--  is the whole rendering (Haskell 2010 §6.3.3's derived `show` for a nullary
--  sum, spelled out). A primitive here would have to read a constructor TAG —
--  representation access for something the language already says.
--
--  Two clauses of ONE method, which is what an instance body may hold exactly
--  as a top-level binding may (§4.4.3): `desugar` merges them into the `case`
--  above. MEASURED against GHC 9.10.3 -XHaskell2010: `show True` is `"True"`,
--  `show False` is `"False"`, `show [True, False]` is `"[True,False]"`.
instance Show Bool where {
    show True = "True";
    show False = "False";
}
--  §6.1.8 derives `Show` for `Maybe` and `Either`, and GHC renders them the
--  way the constructor is WRITTEN there:
--
--      show (Just 1.0)          ==  "Just 1.0"
--      show (Nothing :: Maybe Double) ==  "Nothing"
--      show (Left 1.0)          ==  "Left 1.0"
--
--  Written out rather than derived: `derived_bodies` generates `Eq`/`Ord` only,
--  because those dispatch to a kernel and need no body-per-type, while `show`
--  must call `show` on each payload. This is the same reason `Show Bool` above
--  is written out.
instance (Show a) => Show (Maybe a) where {
    show (Just x) = "Just " ++ show x;
    show Nothing = "Nothing";
}
instance (Show a, Show b) => Show (Either a b) where {
    show (Left x) = "Left " ++ show x;
    show (Right y) = "Right " ++ show y;
}
--  `data Ordering = LT | EQ | GT` (Haskell 2010 §6.3.3) — the same shape as
--  `Show Bool`: a nullary sum's rendering is a `case` over the three spellings,
--  which is exactly §6.3.3's derived `show`. MEASURED against GHC 9.10.3
--  -XHaskell2010: `show LT` is `"LT"`, `show GT` is `"GT"`.
instance Show Ordering where {
    show LT = "LT";
    show EQ = "EQ";
    show GT = "GT";
}
--  `String` is `[Char]`, so its `Show` is the LIST instance at `Char`.
--  §4.3.2 forbids both a synonym head (`instance Show String`) and a concrete
--  argument (`instance Show [Char]`: `Char` is not a type variable), so the
--  standard's own shape is the pair below — measured on GHC 9.10.3 with
--  -XHaskell2010: `instance Sz Char2` and `instance Sz a => Sz [a]` both compile.
--
--  `Char`'s instance quotes the character; the LIST instance delegates through
--  the element's `show`, so `show "ab"` is `""ab""` without a String-specific
--  kernel.
--  `Show Char` is written IN THE LANGUAGE, like the list renderer above.
--
--  Haskell 2010 §2.6 gives ONE escape table for characters and strings, and
--  §6.1.2 gives the rendering: `show 'a'` is the character quoted, `showList`
--  of a `Char` list is the list as a quoted STRING.
--
--  Two helpers, both ordinary definitions:
--    show_char_atom  — one character, escaped if §2.6 says so
--    show_chars_body — prepend one rendered character to an accumulator
--  and the instance itself is two equations. No kernel: the escape table is a
--  `case` over CHAR LITERALS, which the language has (§2.6), and a one-character
--  String is `e : []` — a `Char` and a one-element `[Char]` are the same type by
--  §6.1.2, not by a conversion.
--
--  MEASURED against GHC 9.10.3 (-XHaskell2010): `show 'a'` is `'a'`,
--  `show '\n'` is `'\n'`, `show "ab"` is `"ab"`.
show_char_atom c =
    case c of { '\n' -> "\\n"; '\t' -> "\\t"; '\r' -> "\\r"; '\\' -> "\\\\"; '\'' -> "\\'"; '"' -> "\\\""; e -> e : [] };
show_chars_body acc c = acc ++ show_char_atom c;
instance Show Char where {
    show c = "'" ++ (show_char_atom c ++ "'");
    showList xs = "\"" ++ (foldl show_chars_body "" xs ++ "\"");
}
--  `show` for a list IS `showList` — Haskell 2010 §6.1.2's own equation
--  (`showList xs ""` in GHC; rill spells the `ShowS` result as the `String` it
--  stands for). The class default renders the spine, so the only thing this
--  instance adds is the §6.1.2 delegation, and `Show Char`'s `showList`
--  override is what turns a character list into a quoted string instead.
--
--  MEASURED: `show "ab"` is `"ab"` and `show ([1,2]::[Int])` is `[1,2]` — the
--  same answers GHC 9.10.3 gives under -XHaskell2010.
instance Show a => Show [a] where {
    show xs = showList xs;
};

--  `show` for a RATIO is written IN THE LANGUAGE, like the list renderer and
--  for the same reason (see `show_list_render`) :: the format is a folding of
--  already-rendered text, so no kernel is needed. `(++)` joins, the
--  field projections are `numerator`/`denominator` (they ARE the fields), and
--  the element's own `show` renders each half.
--
--  MEASURED on GHC 9.10.3 under -XHaskell2010: `show (1 % 2)` is `1 % 2` and
--  `show (1 % 2 + 1 % 3)` is `5 % 6` — spaces around `%`, and `%` itself is
--  what puts the quotient in lowest terms, so the renderer inherits H2010's
--  invariant without restating it.
--
--  NOT YET MATCHED: GHC brackets a NEGATIVE numerator (`show ((-1) % 4)` is
--  `(-1) % 4`, while this answers `-1 % 4`). Bracketing needs the sign, which
--  would put `Ord a`/`Num a` into the instance context; that is a deliberate
--  deferral, recorded here so the divergence is not mistaken for an oversight.
instance Show a => Show (Ratio a) where {
    show r = show r.__ratioNum ++ (" % " ++ show r.__ratioDen);
};

--  `Enum` instances (Report §9 lists them for `Int`, `Integer`, `Float`,
--  `Double`). Only the two numeric INTEGER types here: `Float`/`Double` need
--  the Report's separate `numericEnumFrom*` definitions, which are a different
--  surface (and `Float` does not exist in rill).
--
--  These carry an EMPTY body but are NOT kernel-only: `toEnum`/`fromEnum` are
--  the `ToEnum`/`FromEnum` kernels, while `succ`/`pred`/`enumFrom*` are the
--  class's §9 DEFAULT definitions. A marker that only overrides the two minimal
--  methods is the Report's "minimal complete definition", so the default has to
--  be reachable — which is why `primitive` must stay false here.
instance Enum Int where {
    --  GHC 9.10.3 (`GHC/Internal/Enum.hs`, `instance Enum Int`) :: --      toEnum   x = x
    --      fromEnum x = x
    --  Both are the IDENTITY: `Int` is the class's own index type, so no
    --  conversion happens and no instruction is needed. Writing the bodies (an
    --  empty instance left the methods undefined, so lowering fell back to the
    --  `ToEnum` kernel, which converts through `ValueFromInteger` — an `Integer`
    --  opcode — and faulted on the `Int` it was handed :: measured, `succ (1 ::
    --  Int)` died with "`fromInteger` takes an `Integer` ... an `Int` operand is
    --  a lowering bug").
    --
    --  `succ`/`pred` are left to the class defaults, which are GHC's own
    --  (`succ = toEnum . (+1) . fromEnum`, written out as `toEnum (fromEnum x + 1)`).
    --  GHC's `Int` instance adds a bounds check (`xh` maxBound → error); that
    --  belongs with the `Enum` error surface, not with the conversion, so it is
    --  not reproduced here.
    toEnum x = x;
    fromEnum x = x;
}
instance Enum Integer where {
    --  GHC 9.10.3 (`instance Enum Integer`) :: --      toEnum (I# n) = IS n          -- Int -> Integer, by constructors
    --      fromEnum n    = integerToInt n -- Integer -> Int, a NARROWING
    --  `toInteger`/`fromInteger` are the PRELUDE's own conversions and say
    --  exactly this in the same direction, so the bodies are spelled with them
    --  rather than with a new primitive.
    toEnum x = toInteger x;
    fromEnum x = fromInteger x;
}

--  `Integral` instances: the two integer leaf types, exactly as Report §9 lists
--  them (`Ratio a` is `RealFrac`, not `Integral`; `Double` is neither).
--  §6.4.2's methods, as ordinary one-line bodies over their primitives. One
--  instance per TYPE, because the declaration is what says "wrap at 64 bits"
--  versus "stay exact", and `quot` versus `div` is a ROUNDING choice the
--  primitive names.
instance Integral Int where {
    quot x y = __quot_int x y;
    rem x y = __rem_int x y;
    div x y = __div_int x y;
    mod x y = __mod_int x y;
    toInteger x = __to_integer_int x;
}
instance Integral Integer where {
    quot x y = __quot_integer x y;
    rem x y = __rem_integer x y;
    div x y = __div_integer x y;
    mod x y = __mod_integer x y;
    toInteger x = __to_integer_integer x;
}

--  `Real` instances (Report §9 lists `Int`, `Integer`, `Float`, `Double`).
--  `toRational` is the exact `n/1` for the integer tracks; the `Double` body is
--  a SOURCE equation because an exact f64 -> Ratio conversion needs the
--  significand, which no kernel exposes yet (recorded, not silently rounded).
instance Real Int where { }
instance Real Integer where { }
--  §9.5 / `Data.Ratio`: a Ratio is its own rational value.
instance (Integral a) => Real (Ratio a) where { toRational r = r; }

--  The instances have a POLYMORPHIC head (`Ratio a`), and they are EXPLICIT.
--  `derive_eq_ord` also derives a structural `Eq`/`Ord` marker for every
--  comparable declared type (under the bare name `Ratio`), and for a ratio that
--  derivation is WRONG: structurally, `1/2` and `2/4` differ in both fields, so
--  a derived `(==)` answers `False` where GHC answers `True`, and structural
--  `compare` orders by `num` then `den` instead of by value.
--
--  A polymorphic explicit instance registers under the same `Ratio` key and
--  therefore covers every field type: MEASURED `1/2 == 2/4` → `True` at BOTH
--  `Ratio Integer` and `Ratio Int`. A CONCRETE head (`instance Eq (Ratio
--  Integer)`) registers under the full applied key `Ratio Integer` instead, so
--  it covers only that one instantiation and every other field type still falls
--  back to the derived marker: MEASURED, the same concrete instance answers
--  `True` at `Ratio Integer` and `False` at `Ratio Int`. `Rational` is a
--  synonym for `Ratio Integer`, so a concrete head would leave `Ratio` itself
--  half-specified — the polymorphic head is the only spelling that makes the
--  instance mean what the class means.
--
--  `(==)`/`(/=)` are cross-multiplications, exactly the Report's value
--  comparison. The nested `*`/`==` dispatch on the FIELD type (`a`), never on
--  `Ratio a`, so there is no recursion through this instance.
--
--  `(/=)` is written out rather than inherited, even though the `Eq` class
--  declares it as a default body. MEASURED: a class default does not resolve in
--  rill — its stored parameter list is empty (the body is a λ-nest,
--  `\x -> \y -> …`, and the λ parameters never receive the class signature's
--  types), so `compare x y` inside the default fails with "cannot resolve
--  method `compare` of `Ord`: the argument type is not concrete". It is not
--  specific to `Ratio` (a monomorphic user record hits it identically).
--
--  That defect is DISTINCT from the second way `Ord`'s `min`/`max` fail, and
--  the two must not be recorded as one. `min 1.0 2.0` on the PRIMITIVE `Ord
--  Double` never reaches a default body at all: a primitive instance has no
--  source equations, so each of its methods must resolve to a compiler kernel,
--  and `min`/`max` have none — it reports "primitive instance `Ord Double` has
--  no kernel for method `min`". A USER instance that omits `min` fails on the
--  other path (the unresolvable default). Both leave `min`/`max` unusable, but
--  for different reasons and with different fixes, so a fix for one does not
--  close the other.
--
--  Every method below is therefore spelled out, and each one is
--  SELF-CONTAINED: no instance body dispatches a sibling method of its own
--  class, the same reason `Ix (Tuple2 Int Int)` inlines its arithmetic.
instance Eq (Ratio a) where {
    (==) x y = x.__ratioNum * y.__ratioDen == y.__ratioNum * x.__ratioDen;
    (/=) x y = if x.__ratioNum * y.__ratioDen == y.__ratioNum * x.__ratioDen then False else True;
}

--  REDUCTION AND SIGN NORMALISATION. H2010's `Ratio` invariant is "lowest
--  terms with `den > 0`": `Data.Ratio`'s `%` divides by `gcd` and moves any
--  sign onto `num`, and every operation inherits that invariant, so
--  `numerator (1%2 + 1%2)` is `1` and `numerator (3%6)` is `1`.
--  `Ord`'s cross-multiplication and `signum` ASSUME the sign half — `n1/d1 <
--  n2/d2` is `n1*d2 < n2*d1` only when both denominators are positive, because
--  multiplying an inequality by a negative flips it. `Eq` does not need it
--  (cross-multiplication is sign-safe).
--
--  EVERY producing method builds its result through `__ratio_percent`, the
--  builtin kernel that IS `Data.Ratio.%`: it divides both fields by their gcd,
--  moves a negative denominator's sign onto the numerator, and faults on a
--  zero denominator. One normalisation site, reached by the surface `%`, by
--  `+ - * /` and by `recip` alike, so every arithmetic result is in H2010's
--  lowest terms and `numerator`/`denominator` — which are plain FIELD
--  PROJECTIONS — report what GHC reports.
--
--  The kernel is spelled `__ratio_percent`, NOT `%`, and that distinction is
--  load-bearing: an instance body is inlined BY NAME, so calling the surface
--  `%` would let a program's own `(%) a b = Ratio { __ratioNum = 7, __ratioDen = 1 }` answer
--  `a / b`. That is the same defect class Task 3 closed for the zero-
--  denominator fault (a built-in guarantee must not be reachable through a
--  name a program can redefine). `__ratio_percent` is a RESERVED SPELLING
--  compared literally in `infer` and `lower`, ahead of every definition-site
--  arm — the same `__fault` technique — so a user binding of that exact name
--  cannot intercept it either. Programs write `%`; the language's own
--  normalisation uses the kernel. (A `builtin_sigs` entry would NOT be enough:
--  that path resolves AFTER the definition-site arms, and a user
--  `__ratio_percent` answered `a / b` with `7/1` when it did.)
--
--  PAYLOAD-GENERIC, gated by the instance CONTEXT. `Integral` exists
--  (`typeclass (Real a, Enum a) => Integral a`, with `instance Integral Int`
--  and `instance Integral Integer`), so the Report's `Integral a => …` is
--  writable and the arithmetic methods are polymorphic in the field exactly as
--  Haskell 2010 Table 6.1 has them. `__ratio_percent` itself is typed
--  `Integer -> Integer -> Ratio Integer` because `gcd` is, and the methods reach
--  it through their field's own `gcd`; MEASURED, not assumed:
--  `(1 % 2 :: Ratio Int) + / * / recip / negate` all answer, and a
--  `Ratio Double` operation is rejected with "no instance of `Integral` for
--  type `Double`", which is exactly GHC's `No instance for Integral Double`.
--  `negate` and `abs` do not reduce and stay payload-generic regardless.
--
--  (An earlier revision of this comment claimed `Ratio Int` arithmetic was
--  rejected for want of an `Integral` class. That was FALSE once `Integral`
--  landed: `OD-39` records the resolution, and its only open half is the
--  `Buffer` case, not `Ratio`.)
--
--  The alternative — leaving the bodies payload-generic and unreduced — was
--  measured and rejected: `numerator ((1%2) / ((-3)%4))` answered `-4` where
--  GHC answers `-2`. A silent wrong VALUE is worse than a loud type error.
--  `gcd` is a builtin kernel at `Integer` (see `builtin_sigs`), not a Prelude
--  definition: it is a binary-GCD algorithm over `BigInt`, and writing it in
--  the language would need recursion over `Int` fields. Like every
--  `builtin_sigs` name (`show_integer`, `map`, …) it therefore RESERVES the
--  spelling — a user `gcd` is not consulted. That is a divergence from H2010,
--  where `gcd` is an ordinary shadowable Prelude binding, and it is the same
--  divergence the rest of the builtin surface already carries (recorded as an
--  open defect on the builtin-name reservation, not as settled behaviour).

--  `Ord` encodes an order as `-1`/`0`/`1` (see the class declaration above).
--  `compare` is the class's own method; `<`, `<=`, `>`, `>=`, `min` and `max`
--  are declared here too, for the reason given above — their class defaults do
--  not resolve, so an instance that supplied only `compare` would answer
--  `r > s` with "cannot resolve method `compare` of `Ord`". Measured on a
--  monomorphic user record as well, so it is the default mechanism, not the
--  polymorphic head.
instance Ord (Ratio a) where {
    compare x y = if x.__ratioNum * y.__ratioDen < y.__ratioNum * x.__ratioDen then LT else if x.__ratioNum * y.__ratioDen > y.__ratioNum * x.__ratioDen then GT else EQ;
    (<) x y = x.__ratioNum * y.__ratioDen < y.__ratioNum * x.__ratioDen;
    (<=) x y = x.__ratioNum * y.__ratioDen <= y.__ratioNum * x.__ratioDen;
    (>) x y = x.__ratioNum * y.__ratioDen > y.__ratioNum * x.__ratioDen;
    (>=) x y = x.__ratioNum * y.__ratioDen >= y.__ratioNum * x.__ratioDen;
    min x y = if x.__ratioNum * y.__ratioDen <= y.__ratioNum * x.__ratioDen then x else y;
    max x y = if x.__ratioNum * y.__ratioDen <= y.__ratioNum * x.__ratioDen then y else x;
}

--  The zero `negate`/`abs` need is built FROM THE FIELDS (`x.__ratioNum - x.__ratioNum`),
--  not written as a literal: an unannotated `0` is an `Int` today, and an
--  annotated `(0 :: Integer)` would type the whole method at `Integer` only. A
--  field-typed zero keeps `negate` usable at every field type: MEASURED,
--  `negate` on `Ratio Int` works.
--
--  `negate`/`abs` do NOT go through the kernel, because H2010's `negate` is
--  `negate (x :% y) = (-x) :: % y` — it does not re-normalise, and it does not
--  need to: its input is already in lowest terms with `den > 0`, so the result
--  is too. That is GHC parity, and it also keeps `negate` payload-generic
--  (`negate` on `Ratio Int` works; the reduced methods above do not).
--
--  `negate`/`abs`/`signum` are written against `<`, `-` and `+` over the fields
--  (the Report's equations, expanded) rather than routed through the kernels:
--  a `Ratio` is a two-`Integer` record, and H2010's `negate`/`abs`/`signum`
--  for it are ordinary equations, not primitive operations. (The KERNELS for
--  these three now exist for the numeric leaf types and for buffers; a
--  `Ratio` is deliberately not one of their operand kinds — it has a real
--  source body, which is exactly what the class system is for.)
--
--  `abs` is now REACHABLE: `abs` resolves through `Num.abs` like every other
--  method, so `abs r` inlines the body below. Before that routing fix a bare
--  `abs` was intercepted by name in lowering and required a Buffer, so the
--  body was correct by the Report but unexercised.
--
--  `signum` builds its `1` from `fromInteger`, so it is typed at the FIELD's
--  type rather than pinned to `Integer`: `signum` on `Ratio Int` answers
--  `1/1` exactly as GHC's `Data.Ratio` does. (Before literals were
--  `fromInteger` applications the `1` had to be spelled `(1 :: Integer)`,
--  which pinned the whole method to `Integer` fields and left `Ratio Int`
--  unreachable.)
--
--  `fromInteger n = Ratio { __ratioNum = n, __ratioDen = 1 }` and `fromRational r = r` are
--  Haskell 2010 §6.4.1's two literal conversions at `Ratio`: an integer
--  literal at a `Ratio` type builds the ratio `n/1` (the `1` again from
--  `fromInteger`, so it is the field's own type), and a fractional literal is
--  already a `Ratio` value.
--  `instance (Integral a) => Num (Ratio a)` — Report Table 6.1 makes `Ratio a`
--  a `RealFrac`, so its arithmetic is defined only for an `Integral` field: the
--  normalisation goes through `gcd :: Integral a => a -> a -> a`. GHC declares
--  exactly this and rejects `Ratio Double` arithmetic with
--  `No instance for Integral Double` (measured).
instance (Integral a) => Num (Ratio a) where {
    (+) x y = __ratio_percent (x.__ratioNum * y.__ratioDen + y.__ratioNum * x.__ratioDen) (x.__ratioDen * y.__ratioDen);
    (-) x y = __ratio_percent (x.__ratioNum * y.__ratioDen - y.__ratioNum * x.__ratioDen) (x.__ratioDen * y.__ratioDen);
    (*) x y = __ratio_percent (x.__ratioNum * y.__ratioNum) (x.__ratioDen * y.__ratioDen);
    negate x = let z = x.__ratioNum - x.__ratioNum in Ratio { __ratioNum = z - x.__ratioNum, __ratioDen = x.__ratioDen };
    abs x = Ratio { __ratioNum = let z = x.__ratioNum - x.__ratioNum in if x.__ratioNum < z then z - x.__ratioNum else x.__ratioNum, __ratioDen = let z = x.__ratioDen - x.__ratioDen in if x.__ratioDen < z then z - x.__ratioDen else x.__ratioDen };
    signum x = Ratio { __ratioNum = let z = x.__ratioNum - x.__ratioNum in let one = z + fromInteger 1 in if x.__ratioNum < z then z - one else if x.__ratioNum > z then one else z, __ratioDen = fromInteger 1 };
    fromInteger n = Ratio { __ratioNum = n, __ratioDen = fromInteger 1 };
}

--  `(/)` multiplies by the reciprocal: `(n1/d1) / (n2/d2) = (n1*d2)/(d1*n2)`.
--  `recip` swaps the fields. Both go through `__ratio_percent`, so both REDUCE,
--  keep `den > 0`, and fault on a zero denominator — see the normalisation note
--  above; a zero denominator is a fault because H2010's `Ratio` is a partial
--  construction (GHC: "Ratio has zero denominator").
--
--  The fault is spelled `__fault`, NOT `error`. `error` is Prelude §9.1's
--  ordinary, SHADOWABLE binding, and an instance body is inlined BY NAME, so
--  a program's own `error x = Ratio { __ratioNum = 7, __ratioDen = 1 }` would answer this
--  branch and turn `recip (0/1)` into `7/1`. Programs still write `error`;
--  only the language's own partial operations use `__fault`. (The zero-
--  denominator fault now occurs inside `__ratio_percent`, which is uncitable
--  by a program for the same reason; `__fault` remains the general spelling.)
--
--  `__fault` is a single RESERVED SPELLING compared literally in two places
--  (`infer` and `lower`), not a syntactic convention: the lexer has no `__`
--  prefix rule, so a user binding of this exact name is shadowed by the
--  internal arm at every site except where a definition-site arm runs first.
--  The spelling is internal to the PRELUDE and is not part of the language's
--  surface.
--
--  Both bottoms lower to the same `ValueFault` instruction, so the branch has
--  the method's own type and typechecks as GHC's does.
--
--  `fromRational r = r` is the identity because a fractional literal's payload
--  is ALREADY the exact `Rational` the source digits denote (Task 6), so a
--  `Ratio` target needs no conversion — it takes the value as it stands.
--
--  The head carries the Report's own context, `Integral a` (Table 6.1), exactly
--  as `Num (Ratio a)` does. Without it a `Ratio Double` answered `(/)`, `recip`
--  and the `fromRational` the identity — programs GHC rejects with `No instance
--  for Fractional (Ratio Double)`, because `Double` is not `Integral`. The
--  context is what makes the instance conditional on its field type.
instance (Integral a) => Fractional (Ratio a) where {
    (/) x y = __ratio_percent (x.__ratioNum * y.__ratioDen) (x.__ratioDen * y.__ratioNum);
    recip x = __ratio_percent x.__ratioDen x.__ratioNum;
    --  `fromRational` NORMALISES; it is NOT the identity. GHC's instance is
    --  `fromRational (n :% d) = reduce n d` (`GHC.Internal.Real`), and `reduce`
    --  is the same work `__ratio_percent` already does: divide both fields by
    --  their gcd, move a negative denominator's sign onto the numerator, fault
    --  on a zero denominator.
    --
    --  MEASURED against GHC 9.10.3: `print (fromRational (12 % 8))` is `3 % 2`.
    --  With `fromRational r = r` rill answered `12 % 8`, so a `Ratio` reached by
    --  this method could carry a non-lowest-terms value — and `numerator`/
    --  `denominator`, which are plain FIELD PROJECTIONS, reported it. The
    --  literal path never noticed: `BigRational` stores a fraction in lowest
    --  terms, so `0.5 :: Rational` is already `1 % 2` before this method runs
    --  and the two spellings agree there.
    fromRational r = __ratio_percent r.__ratioNum r.__ratioDen;
}

--  `Data.Ratio`'s field projections. These are ORDINARY DEFINITIONS, not
--  builtins: `r.__ratioNum` already reads the field, so a builtin beside it would be
--  two mechanisms for one thing (design §7). They also normalise NOTHING — a
--  projection reports what the value holds (a hand-written
--  `Ratio { __ratioNum = 6, __ratioDen = 8 }` answers `6/8`), which is exactly why the
--  ARITHMETIC bodies above must reduce for their answers to match GHC.
--
--  A bare signature is enough: the body is a single field projection, so the
--  inferred type is already `Ratio a -> a` and the signature only documents
--  it in the Report's spelling.
numerator r :: Ratio a -> a = r.__ratioNum;
denominator r :: Ratio a -> a = r.__ratioDen;

--  `gcd :: Integral a => a -> a -> a` (Haskell 2010 Prelude §6.4.2) — an
--  ORDINARY prelude definition over the reserved `__gcd` kernel, so a program
--  may shadow it exactly as H2010 allows (`gcd` is a Prelude binding, not a
--  keyword). The Report's own signature: BOTH operands and the result are one
--  `Integral` type, so `gcd (12 :: Int) 18` is `Int` and `gcd (12 ::
--  Integer) 18` is `Integer` (GHC measures both).
gcd a b :: Integral a => a -> a -> a = fromInteger (__gcd (toInteger a) (toInteger b));

--  `fromIntegral :: (Integral a, Num b) => a -> b` — Report §9's own
--  definition, `fromInteger . toInteger`, so it needs no new machinery: both
--  halves are methods of classes rill has. `realToFrac` is its `Ratio`
--  companion, `fromRational . toRational`.
fromIntegral a :: (Integral a, Num b) => a -> b = fromInteger (toInteger a);

--  `(%) :: Integer -> Integer -> Ratio Integer` — `Data.Ratio`'s smart
--  constructor, and like `gcd` an ORDINARY, SHADOWABLE prelude definition over
--  the reserved `__ratio_percent` kernel. The `Ratio` arithmetic bodies call
--  the KERNEL, not this spelling, so a program's own `(%)` replaces only what
--  `1 % 2` means to that program, never what `a / b` computes.
--
--  The Report's signature: `Integral a => a -> a -> Ratio a`, so the field
--  type is whatever `Integral` instance the context supplies — `Integer` for
--  `Rational`, `Int` for `Ratio Int`. A `Double` field is rejected because
--  `Double` is not `Integral` (GHC's own reason, measured).
(%) a b :: Integral a => a -> a -> Ratio a = __ratio_percent a b;


--  `Eq`/`Ord` FOR A BUFFER — EXPLICIT, over the samples.
--
--  A buffer CAN be compared: `(==)`/`compare` only READ their operands, so the
--  purity contract that a class method promises is honoured. It cannot be a
--  `Num`, because `(+)` must return a FRESH value while a block addition writes
--  in place (that is why the arithmetic operations are the named
--  `bufferAdd`/`bufferSub`/`bufferMul`/`bufferDiv`).
--
--  The comparison delegates to `bufferCompare`, which reads both blocks in place
--  and copies nothing. Comparing handles instead would compare ADDRESSES: two
--  distinct blocks holding equal samples would differ, and a block would equal
--  its own alias.
--
--  These are written out rather than derived: `FixedBuffer` is a compiler
--  container with no constructors to walk, so `deriving` has nothing to
--  generate — the same reason `Array`'s instances are written by hand (§14.6).
instance Eq (FixedBuffer a) where {
    (==) x y = case bufferCompare x y of { EQ -> True; _ -> False };
};
instance Ord (FixedBuffer a) where {
    compare x y = bufferCompare x y;
};

--  The Faust-style Buffer-arrow combinators (`seq` / `par` / `split` /
--  `merge`) were REMOVED. They were leftovers of the signal surface that was
--  deleted with the `:` / `,` / `<:` / `:>` syntax, and they conflicted with
--  Haskell 2010:
--
--  * `seq` is a Prelude function in Haskell 2010 (`seq :: a -> b -> b`, the
--    strictness primitive). rill's combinator gave the name an unrelated
--    meaning, so an ordinary Haskell 2010 program using `seq` could not be
--    written — a name exists in both languages and meant different things.
--  * `par`, `split` and `merge` are not Prelude names, but they are unused: no
--    test and no library program composes a Buffer arrow with them.
--
--  If they return, they belong as a variation of `do`-notation sugar over
--  `Buffer`, not as value bindings occupying Prelude names.

--  `otherwise` — the GHC Prelude's guard fallback is an ordinary Bool VALUE,
--  not a keyword: `otherwise = True`. A definition here (rather than a token in
--  the lexer) lets a guard read `| otherwise = e` exactly like any other guard,
--  and lets the totality rule recognise the final unconditional alternative
--  without special-casing surface syntax.
otherwise = True;

--  `undefined :: a` (§9.1): an ordinary binding of the polymorphic bottom, so
--  `case undefined of { x -> 1.0 }` is a value and `(undefined :: Double)`
--  faults when demanded. Written as `error` so it is the same bottom as
--  `error "Prelude.undefined"` (GHC 9.10.3).
undefined :: a;
undefined = error "Prelude.undefined";

--  `not :: Bool -> Bool` (§9.1): an ordinary Prelude definition over the
--  constructors, no primitive instruction. Its equations flip the constructor.
not :: Bool -> Bool;
not b = if b then False else True;

--  ---- `Eq`/`Ord` for the LIST (Haskell 2010 §6.1.3) -------------------------
--
--  WRITTEN, not generated: §6.1.3 gives the list its two constructors, and the
--  Report writes the instances structurally over that spine. `[]` equals `[]`;
--  a cons equals a cons when the heads and tails are equal; nothing else is
--  equal. `compare` is lexicographic on the same spine.
--
--  The patterns use `x : xs` — §3.5 gives `:` INFIX syntax, and the parser has
--  no prefix form for it.
instance (Eq a) => Eq [a] where {
    (==) p q = case (p, q) of {
        ([], []) -> True;
        ([], (_ : _)) -> False;
        ((_ : _), []) -> False;
        ((a : as), (b : bs)) -> a == b && as == bs
    };
};

instance (Ord a) => Ord [a] where {
    compare p q = case (p, q) of {
        ([], []) -> EQ;
        ([], (_ : _)) -> LT;
        ((_ : _), []) -> GT;
        ((a : as), (b : bs)) -> if a == b then compare as bs else compare a b
    };
};
"#;

/// --  --- Standard library -----------------------------------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_LIBRARY: &str = r#"
--  --- Standard library -----------------------------------------------------
--  The primitive opaque tokens (`World`/`State`/`STRef`), the `ST`/`IO`
--  monads and their instances, and the opaque io-streams handles
--  (`InputStream`/`OutputStream`).
-- Primitive opaque tokens. `World` names the real-world state (GHC's
-- `RealWorld`); `State s` is the STATE THREAD ITSELF and is declared in
-- `RLC.base` (`Compiler::scalar_kinds`), not in this text: its GHC spelling
-- carries `#`, which is a lexer token here (`Tok::Hash`) and therefore cannot
-- appear in source — measured (`expected RParen, found Hash`).
--
-- GHC: `State# :: * -> ZeroBitType`, and `STRep s a = State# s -> (# State# s,
-- a #)`. The PARAMETER is what makes a region crossing a TYPE error: measured on
-- GHC 9.10.3, a monad shape with `s` absent from the body ACCEPTS a value built
-- at an outer region, while one with `s` present as a field REFUSES it with
-- `Couldn't match type 's' with 'Int'`. The rule is therefore not in `runST` —
-- it is in `s` occurring in the representation.
data World;
"#;

/// --  --- The Integer representation ------------------------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_INTEGER: &str = r#"
--  --- The Integer representation ------------------------------------------
--  `data Integer = IS Int# | IP ByteArray# | IN ByteArray#` lives in the
--  compiler's SHAPES ([`crate::types::compiler::Compiler::shapes`]), exactly as GHC keeps it
--  in `GHC.Num.Integer` while its payload types come from `ghc-prim:GHC.Prim`.
--  A program does not see the representation: measured on GHC 9.10.3, `IS` is
--  not exported by `GHC.Num.Integer` under that name and `I#` is "Data
--  constructor not in scope" without `import GHC.Types`. rill's kernel builds
--  the constructor from IR ([`crate::lower`]'s `emit_integer_constructor`), so
--  the PRELUDE needs neither the declaration nor the payload names.

--  Which constructor a literal's value maps to: 0 = fits `Int#` (will be `IS`),
--  1 = positive beyond `Int#` (`IP`), 2 = negative beyond `Int#` (`IN`). It is a
--  FUNCTION over the existing `Integer`, not a class method: the choice depends
--  on the value, never on a type variable.
integerTag n :: Integer -> Int = __integer_tag n;

--  The `ByteArray#` length a value's magnitude would occupy: whole 8-byte limbs,
--  never a minimal byte string (design §1.2, §2.6).
integerMagnitudeBytes n :: Integer -> Int = __integer_magnitude_bytes n;

--  The four primitive conversions (`unboxInt`, `boxInt`, `unboxDouble`,
--  `boxDouble`) live in the PRIMITIVE module, because their signatures name
--  the unboxed types — exactly as GHC keeps them beside `Int#` in `GHC.Exts`
--  rather than in the Prelude. The byte-container pair is GONE: a program
--  cannot mint a `ByteArray#`, so it could never call one, and the literal
--  path constructs `IP`/`IN` from the magnitude directly.
-- The `ST` family lives in its OWN module, `RLC.Internal.ST`, exactly as
-- GHC keeps `State#` in `ghc-prim:GHC.Prim` and `ST`/`STRef` in
-- `ghc-internal:GHC.Internal.ST`. `STRef`/`STArray`/`ST` are imported from there.
instance Functor STM where {
    fmap g m = STM (\s -> case m of { STM run -> case run s of { p -> case __stm_retry_flag (__unbox2_first p) of { r -> if r then __stm_retry (__unbox2_first p) else __mk_unboxed_tuple2 (__unbox2_first p) (g (__unbox2_second p)) } } });
}
instance Functor IO where {
    fmap g m = IO (\w -> case runIO m of { IO run -> case run w of { p -> __mk_unboxed_tuple2 (__unbox2_first p) (g (__unbox2_second p)) } });
}

--  The tower is EXPLICIT, as in GHC 9.10.3: `instance Monad T` REQUIRES
--  `instance Applicative T`, which requires `instance Functor T`
--  (measured: `instance Monad Box` alone is `No instance for 'Applicative Box'
--  arising from the superclasses`). rill does NOT synthesise a superclass
--  instance — a synthesised one would be a second source of truth for the same
--  pair, and its body referenced methods the class variable could not yet
--  select.
instance Applicative Maybe where {
    pure x = Just x;
    (<*>) mf mx = case mf of { Nothing -> Nothing; Just g -> case mx of { Nothing -> Nothing; Just x -> Just (g x) }; };
}

instance Monad Maybe where {
    return x = Just x;
    (>>=) m f = case m of { Nothing -> Nothing; Just x -> f x; };
    fail s = Nothing;
}
instance Applicative [] where {
    pure x = x : [];
    (<*>) fs xs = concatMap (\ g -> map g xs) fs;
}
instance Monad [] where {
    return x = x : [];
    (>>=) xs f = concatMap f xs;
    fail s = [];
}

-- A transactional variable: shared between threads by design, so it carries NO
-- phantom region parameter (GHC: `data TVar a`, no `s`).
data TVar a;
--  Its body names `State#`, so — like `ST` — it is declared in RUST
--  (`Compiler::kinds`), not here: `#` is a symbol character (§2.2), not an
--  identifier one. Its state is the REAL WORLD's, the one `IO` threads.
-- The state-threading IO monad: `IO a` is an action from the real-world token
-- to the advanced token AND the result. The runner supplies the token; it is an
-- opaque value only the runtime holds. Declared in RUST like `ST`, because its
-- field names `State#` (GHC: `newtype IO a = IO (State# RealWorld -> (# State#
-- RealWorld, a #))`).
-- Opaque stream handles: only runtime effects create them, so no program text
-- can construct, project, or match one (`fromList`/`stdout` are values/effects
-- that yield a handle).
data InputStream  a;
data OutputStream a;

--  `runIO act` opens a child region of the world (the region stack of the
--  current world), applies the action to the world moniker, escapes the result
--  to the parent region and closes the child region. IO actions compose by
--  ordinary application; nesting is unbounded.
runIO :: forall a. IO a -> IO a;
runIO act = IO (\w -> case __io_enter w of { s -> case act of { IO run -> case run s of { p -> __io_exit (__unbox2_first p) (__unbox2_second p) } } });

--  --- State, STM and stream operations -----------------------------------------
--  Every public operation below is ordinary library code over the hidden
--  state-taking leaf symbols. The phantom state is threaded by the ordinary
--  rank-N type system: `runST :: (forall s. ST s a) -> a` creates a fresh `s`
--  at the call site, and `ST s a` has one representation — `State# s ->
--  (# State# s, a #)` — so the action is just an ordinary unary function.
runST :: (forall s. ST s a) -> a;
runST act = case act of { ST run -> case __new_state () of { s -> case run s of { p -> __close_state (__unbox2_first p) (__unbox2_second p) } } };

runSTArray :: forall i e. (forall s. ST s (STArray s i e)) -> Array i e;
runSTArray act = case act of { ST run -> case __new_state () of { s -> case run s of { p -> __close_starray (__unbox2_first p) (__unbox2_second p) } } };

newSTRef :: forall s a. a -> ST s (STRef s a);
newSTRef x = ST (\s -> __new_st_ref x s);
readSTRef :: forall s a. STRef s a -> ST s a;
readSTRef r = ST (\s -> __read_st_ref r s);
writeSTRef :: forall s a. STRef s a -> a -> ST s ();
writeSTRef r x = ST (\s -> __write_st_ref r x s);
modifySTRef :: forall s a. STRef s a -> (a -> a) -> ST s ();
modifySTRef r f = ST (\s -> case readSTRef r of { ST run -> case run s of { p -> case writeSTRef r (f (__unbox2_second p)) of { ST run2 -> run2 (__unbox2_first p) } } });

newArrayFlat :: forall s e i. Tuple2 i i -> Int -> e -> ST s (STArray s i e);
newArrayFlat b n x = ST (\s -> __new_array_flat b n x s);
readArrayFlat :: forall s e i. STArray s i e -> Int -> ST s e;
readArrayFlat a i = ST (\s -> __read_array_flat a i s);
writeArrayFlat :: forall s e i. STArray s i e -> Int -> e -> ST s ();
writeArrayFlat a i x = ST (\s -> __write_array_flat a i x s);
modifyArrayFlat :: forall s e i. STArray s i e -> Int -> (e -> e) -> ST s ();
modifyArrayFlat a i f = ST (\s -> case readArrayFlat a i of { ST run -> case run s of { p -> case writeArrayFlat a i (f (__unbox2_second p)) of { ST run2 -> run2 (__unbox2_first p) } } });
getBounds :: forall s i e. STArray s i e -> ST s (Tuple2 i i);
getBounds a = ST (\s -> __get_array_bounds a s);
getElems :: forall s e i. STArray s i e -> ST s [e];
getElems a = ST (\s -> __get_array_elems a s);

newArrayFromListFlat :: forall s e i. Tuple2 i i -> Int -> [e] -> ST s (STArray s i e);
newArrayFromListFlat b n xs = ST (\s -> case __new_array_flat b n (__array_hole) s of {
    p -> case fillArray (__unbox2_second p) n 0 xs of {
        ST run -> case run (__unbox2_first p) of {
            q -> __mk_unboxed_tuple2 (__unbox2_first q) (__unbox2_second p)
        }
    }
});
fillArray :: forall s e i. STArray s i e -> Int -> Int -> [e] -> ST s ();
fillArray a n i xs = ST (\s ->
    if i >= n then __mk_unboxed_tuple2 s () else case xs of {
        [] -> __mk_unboxed_tuple2 s ();
        (y : ys) -> case __write_array_flat a i y s of {
            p -> case fillArray a n (i + 1) ys of {
                ST run -> run (__unbox2_first p)
            }
        }
    });

newBuffer :: forall s e. Int -> e -> ST s (STBuffer s e);
newBuffer n x = ST (\s -> __new_st_buffer n x s);
bufferFillInPlace :: forall s e. e -> STBuffer s e -> ST s (STBuffer s e);
bufferFillInPlace x b = ST (\s -> __buffer_fill_in_place x b s);

retry :: STM Double;
retry = STM (\s -> __stm_retry s);
orElse :: forall a. STM a -> STM a -> STM a;
orElse a b = STM (\s -> case __stm_write_mark s of {
    m -> case a of {
        STM runa -> case runa s of {
            p -> case __stm_retry_flag (__unbox2_first p) of {
                True -> case __stm_clear_retry m (__unbox2_first p) of {
                    s2 -> case b of {
                        STM runb -> runb s2
                    }
                };
                False -> p
            }
        }
    }
});
newTVar :: Double -> STM (TVar Double);
newTVar x = STM (\s -> __new_tvar x s);
readTVar :: TVar Double -> STM Double;
readTVar t = STM (\s -> __read_tvar t s);
writeTVar :: TVar Double -> Double -> STM ();
writeTVar t x = STM (\s -> __write_tvar t x s);

atomically :: forall a. STM a -> IO a;
atomically act = atomically_go 0 act;
atomically_go :: forall a. Int -> STM a -> IO a;
atomically_go n act = IO (\w -> case __stm_begin_attempt w of {
    s -> case act of {
        STM run -> case run s of {
            p -> case __stm_end_attempt (__unbox2_first p) (__unbox2_second p) of {
                m -> case m of {
                    Just a -> __mk_unboxed_tuple2 w a;
                    Nothing -> case runIO (atomically_go (n + 1) act) of {
                        IO run2 -> run2 w
                    }
                }
            }
        }
    }
});

forkIO :: IO () -> IO ();
forkIO act = IO (\s -> __fork_io act s);

--  io-streams. The memory/console paths are leaf operations over the stream
--  table; the closure-backed `make*Stream` handles are driven by ordinary
--  application in the language (their action/handler is handed back by a leaf
--  and applied here), never by a Rust callback.
fromList :: forall a. [a] -> IO (InputStream a);
fromList xs = IO (\s -> case __stream_new_input s of {
    p -> case runIO (fillInput (__unbox2_second p) xs) of {
        IO run -> case run (__unbox2_first p) of {
            q -> __mk_unboxed_tuple2 (__unbox2_first q) (__unbox2_second p)
        }
    }
});
fillInput :: forall a. InputStream a -> [a] -> IO ();
fillInput h xs = IO (\s -> case xs of {
    [] -> __mk_unboxed_tuple2 s ();
    (y : ys) -> case __stream_append y h s of {
        p -> case fillInput h ys of {
            IO run -> run (__unbox2_first p)
        }
    }
});

read :: forall a. InputStream a -> IO (Maybe a);
read h = IO (\s ->
    case __stream_is_source h s of {
        False -> __stream_read_direct h s;
        True -> case __stream_has_pushback h s of {
            True -> case __stream_pop_pushback h s of {
                p -> __mk_unboxed_tuple2 (__unbox2_first p) (Just (__unbox2_second p))
            };
            False -> case __stream_source_eof h s of {
                True -> __mk_unboxed_tuple2 s Nothing;
                False -> case __stream_source_action h s of {
                    p -> case runIO (__unbox2_second p) of {
                        IO run -> case run (__unbox2_first p) of {
                            q -> __stream_source_result (__unbox2_second q) h (__unbox2_first q)
                        }
                    }
                }
            }
        }
    });

--  Test-support helper: drain an input stream to a list. The public io-streams
--  name is `toList`.
readAll :: forall a. InputStream a -> IO [a];
readAll h = IO (\s -> case runIO (read h) of {
    IO run -> case run s of {
        p -> case __unbox2_second p of {
            mb -> case mb of {
                Nothing -> __mk_unboxed_tuple2 (__unbox2_first p) [];
                Just x -> case runIO (readAll h) of {
                    IO run2 -> case run2 (__unbox2_first p) of {
                        q -> __mk_unboxed_tuple2 (__unbox2_first q) (x : __unbox2_second q)
                    }
                }
            }
        }
    }
});

toList :: forall a. InputStream a -> IO [a];
toList h = readAll h;

peek :: forall a. InputStream a -> IO (Maybe a);
peek h = IO (\s -> case runIO (read h) of {
    IO run -> case run s of {
        p -> case __unbox2_second p of {
            Nothing -> __mk_unboxed_tuple2 (__unbox2_first p) Nothing;
            Just x -> case runIO (unRead x h) of {
                IO run2 -> case run2 (__unbox2_first p) of {
                    q -> __mk_unboxed_tuple2 (__unbox2_first q) (Just x)
                }
            }
        }
    }
});

atEOF :: forall a. InputStream a -> IO Bool;
atEOF h = IO (\s ->
    case __stream_is_source h s of {
        False -> __stream_at_end_direct h s;
        True -> case __stream_has_pushback h s of {
            True -> __mk_unboxed_tuple2 s False;
            False -> case __stream_source_eof h s of {
                True -> __mk_unboxed_tuple2 s True;
                False -> case __stream_source_action h s of {
                    p -> case runIO (__unbox2_second p) of {
                        IO run -> case run (__unbox2_first p) of {
                            q -> case __stream_source_result (__unbox2_second q) h (__unbox2_first q) of {
                                r -> case __unbox2_second r of {
                                    mb -> case mb of {
                                        Nothing -> __mk_unboxed_tuple2 (__unbox2_first r) True;
                                        Just x -> case __stream_unread x h (__unbox2_first r) of {
                                            u -> __mk_unboxed_tuple2 (__unbox2_first u) False
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });

unRead :: forall a. a -> InputStream a -> IO ();
unRead x h = IO (\s -> __stream_unread x h s);

write :: forall a. Maybe a -> OutputStream a -> IO ();
write mb out = IO (\s ->
    case __stream_is_sink out s of {
        False -> __stream_write_direct mb out s;
        True -> case __stream_sink_closed out s of {
            True -> __mk_unboxed_tuple2 s ();
            False -> case __stream_sink_handler out s of {
                p -> case (__unbox2_second p) mb of {
                    act -> case runIO act of {
                        IO run -> case run (__unbox2_first p) of {
                            q -> __stream_sink_mark mb out (__unbox2_first q)
                        }
                    }
                }
            }
        }
    });

writeTo :: forall a. OutputStream a -> Maybe a -> IO ();
writeTo out mb = write mb out;

makeInputStream :: forall a. IO (Maybe a) -> IO (InputStream a);
makeInputStream act = IO (\s -> __stream_make_input act s);
makeOutputStream :: forall a. (Maybe a -> IO ()) -> IO (OutputStream a);
makeOutputStream h = IO (\s -> __stream_make_output h s);

connect :: forall a. InputStream a -> OutputStream a -> IO ();
connect inp out = IO (\s -> case runIO (read inp) of {
    IO run -> case run s of {
        p -> case __unbox2_second p of {
            mb -> case mb of {
                Nothing -> case runIO (write Nothing out) of {
                    IO run2 -> run2 (__unbox2_first p)
                };
                Just x -> case runIO (write (Just x) out) of {
                    IO run2 -> case run2 (__unbox2_first p) of {
                        q -> case runIO (connect inp out) of {
                            IO run3 -> run3 (__unbox2_first q)
                        }
                    }
                }
            }
        }
    }
});

connectTo :: forall a. OutputStream a -> InputStream a -> IO ();
connectTo out inp = connect inp out;

supply :: forall a. InputStream a -> OutputStream a -> IO ();
supply inp out = IO (\s -> case runIO (read inp) of {
    IO run -> case run s of {
        p -> case __unbox2_second p of {
            mb -> case mb of {
                Nothing -> __mk_unboxed_tuple2 (__unbox2_first p) ();
                Just x -> case runIO (write (Just x) out) of {
                    IO run2 -> case run2 (__unbox2_first p) of {
                        q -> case runIO (supply inp out) of {
                            IO run3 -> run3 (__unbox2_first q)
                        }
                    }
                }
            }
        }
    }
});

supplyTo :: forall a. OutputStream a -> InputStream a -> IO ();
supplyTo out inp = supply inp out;

appendInputStream :: forall a. InputStream a -> InputStream a -> IO (InputStream a);
appendInputStream s1 s2 = makeInputStream (IO (\s -> case runIO (read s1) of {
    IO run -> case run s of {
        p -> case __unbox2_second p of {
            mb -> case mb of {
                Nothing -> case runIO (read s2) of {
                    IO run2 -> run2 (__unbox2_first p)
                };
                Just x -> __mk_unboxed_tuple2 (__unbox2_first p) (Just x)
            }
        }
    }
}));

concatInputStreams :: forall a. [InputStream a] -> IO (InputStream a);
concatInputStreams sis = makeInputStream (concatRead sis);

concatRead :: forall a. [InputStream a] -> IO (Maybe a);
concatRead sis = IO (\s -> case sis of {
    [] -> __mk_unboxed_tuple2 s Nothing;
    (h : hs) -> case runIO (read h) of {
        IO run -> case run s of {
            p -> case __unbox2_second p of {
                Nothing -> case runIO (concatRead hs) of {
                    IO run2 -> run2 (__unbox2_first p)
                };
                Just x -> __mk_unboxed_tuple2 (__unbox2_first p) (Just x)
            }
        }
    }
});

nullInput :: forall a. IO (InputStream a);
nullInput = makeInputStream (IO (\s -> __mk_unboxed_tuple2 s Nothing));

nullOutput :: forall a. IO (OutputStream a);
nullOutput = makeOutputStream (\_ -> IO (\s -> __mk_unboxed_tuple2 s ()));

lockingInputStream :: forall a. InputStream a -> IO (InputStream a);
lockingInputStream h = return h;

lockingOutputStream :: forall a. OutputStream a -> IO (OutputStream a);
lockingOutputStream o = return o;

--  --- System.IO.Streams.List ------------------------------------------------
--  The list conversions and utilities of the io-streams standard surface.
appendStream :: forall a. a -> InputStream a -> IO ();
appendStream x h = IO (\s -> __stream_append x h s);

writeList :: forall a. [a] -> OutputStream a -> IO ();
writeList xs out = IO (\s -> case xs of {
    [] -> __mk_unboxed_tuple2 s ();
    (y : ys) -> case runIO (write (Just y) out) of {
        IO run -> case run s of {
            p -> case runIO (writeList ys out) of {
                IO run2 -> run2 (__unbox2_first p)
            }
        }
    }
});

outputToList :: forall a b. (OutputStream a -> IO b) -> IO [a];
outputToList act = IO (\s -> case runIO (fromList []) of {
    IO rf -> case rf s of {
        p -> (\buf -> case runIO (makeOutputStream (\m -> case m of {
            Nothing -> IO (\s -> __mk_unboxed_tuple2 s ());
            Just x -> appendStream x buf
        })) of {
            IO ro -> case ro (__unbox2_first p) of {
                q -> case runIO (act (__unbox2_second q)) of {
                    IO ra -> case ra (__unbox2_first q) of {
                        r -> case runIO (toList buf) of {
                            IO rt -> rt (__unbox2_first r)
                        }
                    }
                }
            }
        }) (__unbox2_second p)
    }
});

listOutputStream :: forall c. IO (OutputStream c, IO [c]);
listOutputStream = IO (\s -> case runIO (fromList []) of {
    IO rf -> case rf s of {
        p -> (\buf -> case runIO (makeOutputStream (\m -> case m of {
            Nothing -> IO (\s -> __mk_unboxed_tuple2 s ());
            Just x -> appendStream x buf
        })) of {
            IO ro -> case ro (__unbox2_first p) of {
                q -> __mk_unboxed_tuple2 (__unbox2_first q) (__unbox2_second q, toList buf)
            }
        }) (__unbox2_second p)
    }
});

concatLists :: forall a. InputStream [a] -> IO (InputStream a);
concatLists inp = makeInputStream (concatNext inp);

concatNext :: forall a. InputStream [a] -> IO (Maybe a);
concatNext inp = IO (\s -> case runIO (read inp) of {
    IO r -> case r s of {
        p -> case __unbox2_second p of {
            Nothing -> __mk_unboxed_tuple2 (__unbox2_first p) Nothing;
            Just xs -> case xs of {
                [] -> case runIO (concatNext inp) of {
                    IO r2 -> r2 (__unbox2_first p)
                };
                (y : ys) -> case ys of {
                    [] -> __mk_unboxed_tuple2 (__unbox2_first p) (Just y);
                    _ -> case runIO (unRead ys inp) of {
                        IO ru -> case ru (__unbox2_first p) of {
                            q -> __mk_unboxed_tuple2 (__unbox2_first q) (Just y)
                        }
                    }
                }
            }
        }
    }
});

chunkList :: forall a. Int -> InputStream a -> IO (InputStream [a]);
chunkList n inp = makeInputStream (readChunk n inp);

readChunk :: forall a. Int -> InputStream a -> IO (Maybe [a]);
readChunk n inp = IO (\s -> case runIO (read inp) of {
    IO r -> case r s of {
        p -> case __unbox2_second p of {
            Nothing -> __mk_unboxed_tuple2 (__unbox2_first p) Nothing;
            Just x -> case runIO (readChunkMore (n - 1) inp) of {
                IO rm -> case rm (__unbox2_first p) of {
                    q -> __mk_unboxed_tuple2 (__unbox2_first q) (Just (x : __unbox2_second q))
                }
            }
        }
    }
});

readChunkMore :: forall a. Int -> InputStream a -> IO [a];
readChunkMore n inp = if n <= 0 then IO (\s -> __mk_unboxed_tuple2 s []) else IO (\s -> case runIO (read inp) of {
    IO r -> case r s of {
        p -> case __unbox2_second p of {
            Nothing -> __mk_unboxed_tuple2 (__unbox2_first p) [];
            Just x -> case runIO (readChunkMore (n - 1) inp) of {
                IO rm -> case rm (__unbox2_first p) of {
                    q -> __mk_unboxed_tuple2 (__unbox2_first q) (x : __unbox2_second q)
                }
            }
        }
    }
});

chunkListWith :: forall a. (a -> Int -> Bool) -> InputStream a -> IO (InputStream [a]);
chunkListWith p inp = makeInputStream (readChunkWith p inp);

readChunkWith :: forall a. (a -> Int -> Bool) -> InputStream a -> IO (Maybe [a]);
readChunkWith p inp = IO (\s -> case runIO (read inp) of {
    IO r -> case r s of {
        q -> case __unbox2_second q of {
            Nothing -> __mk_unboxed_tuple2 (__unbox2_first q) Nothing;
            Just x -> case p x 1 of {
                True -> __mk_unboxed_tuple2 (__unbox2_first q) (Just (x : []));
                False -> case runIO (readChunkWithMore p inp 2) of {
                    IO rm -> case rm (__unbox2_first q) of {
                        r2 -> __mk_unboxed_tuple2 (__unbox2_first r2) (Just (x : __unbox2_second r2))
                    }
                }
            }
        }
    }
});

readChunkWithMore :: forall a. (a -> Int -> Bool) -> InputStream a -> Int -> IO [a];
readChunkWithMore p inp count = IO (\s -> case runIO (read inp) of {
    IO r -> case r s of {
        q -> case __unbox2_second q of {
            Nothing -> __mk_unboxed_tuple2 (__unbox2_first q) [];
            Just x -> case p x count of {
                True -> __mk_unboxed_tuple2 (__unbox2_first q) (x : []);
                False -> case runIO (readChunkWithMore p inp (count + 1)) of {
                    IO rm -> case rm (__unbox2_first q) of {
                        r2 -> __mk_unboxed_tuple2 (__unbox2_first r2) (x : __unbox2_second r2)
                    }
                }
            }
        }
    }
});

--  §9.1 `print`: render a value with `show` and write it to `stdout`. Written
--  in the language; rill's `write`/`stdout` are the stream effect it stands on.
print x :: Show a => a -> IO () = write (Just (show x)) stdout;

-- Haskell 2010 §4.4.2 / the Prelude: `(++) :: [a] -> [a] -> [a]` is an
-- ordinary function, MONOMORPHIC to lists (it is NOT `Monoid.mappend`
-- generalized). Defined here so `(++)` is usable as a first-class value
-- (`foldl (++) …`, `f = (++)`), not only as a parser-level infix. The infix
-- `a ++ b` desugars to this same name.
--  `(++)` is the recursive language definition below (PRELUDE_LIST).

instance Monoid Double where { mempty = 0.0; mappend a b = a + b; }
-- Haskell 2010's `instance Monoid [a]` delegates TO `++` (`mappend = (++)`),
-- not the other way round: `++` is the primitive and the instance is the
-- derived form.
instance Monoid [a] where { mempty = []; mappend a b = a ++ b; }

instance Functor [] where { fmap g xs = map g xs; }
instance Functor Maybe where {
    fmap g m = case m of { Nothing -> Nothing; Just x -> Just (g x); };
}
--  `Monad`/`Applicative` instances in this prelude use these as their `fmap`;
--  written out because a superclass instance is REQUIRED, not synthesised.

instance Applicative STM where {
    pure x = STM (\s -> __mk_unboxed_tuple2 s x);
    (<*>) mf mx = STM (\s -> case mf of { STM runf -> case runf s of { p -> case __stm_retry_flag (__unbox2_first p) of { r -> if r then __stm_retry (__unbox2_first p) else case mx of { STM runx -> case runx (__unbox2_first p) of { q -> case __stm_retry_flag (__unbox2_first q) of { r2 -> if r2 then __stm_retry (__unbox2_first q) else __mk_unboxed_tuple2 (__unbox2_first q) ((__unbox2_second p) (__unbox2_second q)) } } } } } });
}
instance Monad STM where {
    return x = STM (\s -> __mk_unboxed_tuple2 s x);
    (>>=) act k = STM (\s -> case act of { STM run -> case run s of { p -> case __stm_retry_flag (__unbox2_first p) of { r -> if r then __stm_retry (__unbox2_first p) else case k (__unbox2_second p) of { STM run2 -> run2 (__unbox2_first p) } } } });
};

instance Applicative IO where {
    pure x = IO (\w -> __mk_unboxed_tuple2 w x);
    (<*>) mf mx = IO (\w -> case runIO mf of { IO runf -> case runf w of { p -> case runIO mx of { IO runx -> case runx (__unbox2_first p) of { q -> __mk_unboxed_tuple2 (__unbox2_first q) ((__unbox2_second p) (__unbox2_second q)) } } } });
    (*>) m k = IO (\w -> case runIO m of { IO run -> case run w of { p -> case runIO k of { IO run2 -> run2 (__unbox2_first p) } } });
}
instance Monad IO where {
    return x = IO (\w -> __mk_unboxed_tuple2 w x);
    (>>) m k = (*>) m k;
    (>>=) act k = IO (\w -> case runIO act of { IO run -> case run w of { p -> case runIO (k (__unbox2_second p)) of { IO run2 -> run2 (__unbox2_first p) } } });
};

"#;

/// --  --- Tuple projections (Haskell 2010 §6.1.6) -----------------------------
///
/// One SECTION of the Prelude's source. The Prelude is the concatenation of
/// every `PRELUDE_*` constant ([`PRELUDE`]), so a section can be moved or
/// edited without touching a single raw-string boundary — MEASURED: a whole-text
/// constant made an edit silently swallow the following declarations THREE times
/// in one session, because `r#"` … `"#;` boundaries are invisible.
pub(crate) const PRELUDE_TUPLE: &str = r#"
--  --- Tuple projections (Haskell 2010 §6.1.6) -----------------------------
--  A tuple has NO SELECTORS: `fst`/`snd` are ordinary functions that pattern
--  match, and GHC answers `Variable not in scope: first` for a tuple field
--  (measured). These two are the report's only tuple projections, for arity 2;
--  a higher arity has none, and its components are reached by matching.
fst (a, b) = a;
snd (a, b) = b;

--  --- `id`, `const`, `flip` (§9.1) -------------------------------------------
--  Ordinary Prelude FUNCTIONS, written in the language: none of them recurses,
--  so Strict accepts them and no kernel is involved. They were missing
--  entirely, which is why `map id xs` and `foldl (flip f)` did not compile.
--
--  `id` is the identity; `const` discards its second argument (the Standard
--  Prelude's `const x _ = x`); `flip` swaps the first two arguments of a binary
--  function (`flip f x y = f y x`). Each is a λ-nest, which is what a
--  two-parameter definition IS (§4.4.3.1), so the execution system applies them
--  one argument at a time like any other function.
id x = x;
const x _ = x;
flip f x y = f y x;

"#;

/// THE STORAGE LIBRARY'S SOURCE (`Data.Array`), split out of `PRELUDE`.
///
/// §9 declares NO `Array`: `array`, `listArray`, `bounds`, `elems`, `(!)`,
/// `accumArray`, `ixmap`, `update`, `accum` and the `STArray` wrappers belong to
/// a library. They sat inside `PRELUDE` because that was the only text module
/// with `Ix` in scope, and MEASURED consequence: `prelude` could not be compiled
/// without the flat storage primitives, so those primitives could not live in
/// `Data.Array` where a program reaches them.
/// --  --- `Data.Ix` (Haskell 2010 §14, chapter "Data.Array") -------------------
///
/// The index classes and their instances, in the module chapter 14 puts them in.
/// Chapter 14's own contents list gives `Data.Array`, `Data.Ix` and `Data.List`;
/// the class `Ix` and its four methods belong to `Data.Ix`, which is why a
/// program that indexes an `Array` imports BOTH.
///
/// The class ITSELF stays in the Prelude (see `PRELUDE_ENUM`'s `class Ix i`),
/// because a class is global evidence: an `Ix` instance declared here must be
/// visible to a program that never imported this module, exactly as `Eq` and
/// `Ord` instances are. Only the four standard INSTANCES live here.
pub(crate) const ARROW: &str = r#"
module Control.Arrow where

import RLC.base;

--  --- `Arrow` (a LIBRARY module, NOT the Prelude) ----------------------------
--  Haskell 2010 §9 does not declare `Arrow`; it is `Control.Arrow`. GHC 9.10.3
--  measures `:i Arrow` as `Not in scope`, and a program declaring its own
--  `class Arrow` compiles with no flags — so putting it in the Prelude made a
--  user declaration AMBIGUOUS (measured: `binding_count("Arrow") == 2`) where
--  the standard allows one.
--
--  Keeping the class here is what makes `arr` dispatchable: with ONE visible
--  declaration there is no ambiguity for inference to give up on.

data Kleisli m a b = Kleisli { unKleisli :: a -> m b };

class Arrow a where {
    arr :: (b -> c) -> a b c;
    first :: a b c -> a (Tuple2 b d) (Tuple2 c d);
    compose :: a b c -> a c d -> a b d;
    --  A DEFAULT body is a lambda-nest over the method's parameters (Haskell
    --  2010 §4.3.1: `cdecl -> (funlhs | var) rhs`, the same shape as any
    --  definition). Every other class in this Prelude writes it that way —
    --  `(/=) = \ x -> \ y -> if x == y …`, `min = \ x -> \ y -> …`,
    --  `succ = \ x -> toEnum …`, `showList = \ xs -> …`.
    --
    --  These three did NOT: they were written as an application of the FIRST
    --  parameter (`k (compose …)`, `f g (compose …)`), which α-converts to
    --  `\ order0 -> compose (…) (…) (…)` — the body then applied its own first
    --  parameter as a FUNCTION of the composition's arguments. The signature
    --  says `second`'s parameter is an ARROW (`a b c`), and `k …` is not how a
    --  value of arrow type is applied, so the instantiation produced
    --  `k :: a b c` applied to an `a (Tuple2 d b) (Tuple2 d c)`, and dispatch
    --  failed at the class variable :: --
    --    second (arr (\x -> x + 1.0))  →  cannot resolve method `compose` of
    --    `Arrow`: the argument type does not apply `a`          (measured)
    --
    --  GHC 9.10.3 parses an equivalent body and accepts it, because the ORDER
    --  there is the lambda's, not the parameter's.
    second :: a b c -> a (Tuple2 d b) (Tuple2 d c) =
        \ k -> compose (compose (arr (\ p -> case p of { (a, b) -> (b, a) })) (first k)) (arr (\ p -> case p of { (a, b) -> (b, a) }));
    both :: a b c -> a d e -> a (Tuple2 b d) (Tuple2 c e) =
        \ f -> \ g -> compose (first f) (second g);
    fan :: a b c -> a b d -> a b (Tuple2 c d) =
        \ f -> \ g -> compose (arr (\ x -> (x, x))) (both f g);
}

instance (Monad m) => Arrow (Kleisli m) where {
    arr f = Kleisli (\ x -> return (f x));
    first k = Kleisli (\ p -> case p of { (a, b) -> k.unKleisli a >>= (\ z -> return ((z, b))) });
    compose k1 k2 = Kleisli (\ x -> k1.unKleisli x >>= (\ y -> k2.unKleisli y));
}
"#;

/// THE FOLDING LIBRARY (`Data.Foldable`), split out of `PRELUDE`.
///
/// GHC 9.10.3 does not ship `Foldable` in the Prelude as ONE unit: the class and
/// the list-shaped methods (`foldMap`, `foldr`, `foldl`, `length`, `null`,
/// `elem`, `sum`, `product`, `maximum`, `minimum`, `foldr1`, `foldl1`, `foldl'`)
/// ARE in `Prelude`, while `toList`, `fold`, `foldMap'` and `foldr'` are NOT
/// (MEASURED: each is `Variable not in scope` without `import Data.Foldable`).
///
/// The class and its instances live in THIS module. `length`/`sum`/`elem`/…
/// keep working without an import because the Prelude's header re-exports them
/// by name (`Foldable(foldMap, foldr, …, sum, product)`, §5.2 form 2 — a class
/// with its own method list), while `toList`/`fold`/`foldMap'`/`foldr'` are
/// reached with `import Data.Foldable`. That is GHC's split, stated in the same
/// form GHC's own `Prelude` uses.
/// THE CLASS LAYER (`RLC.Classes`), split out of `PRELUDE`.
///
/// GHC keeps the classes BELOW the Prelude, in modules a program does not
/// import by name:
///
///   `Eq`, `Ord`            -> `ghc-prim:GHC.Classes`
///   `Functor`, `Applicative`, `Monad`, `Monoid` -> `GHC.Internal.Base`
///   `Show`                 -> `GHC.Internal.Show`
///   `Num`                  -> `GHC.Internal.Num`
///   `Enum`                 -> `GHC.Internal.Enum`
///   `Foldable`             -> `GHC.Internal.Data.Foldable`
///   (all MEASURED with `:info` on 9.10.3)
///
/// and `Prelude` is a thin shell that IMPORTS them. rill had all of them inside
/// the Prelude text, which made `Data.Foldable` impossible: `Foldable`'s methods
/// name `Monoid`, `mappend`, `mempty`, `Eq`, `Ord`, `Num`, `max` and `min`, all
/// declared by the module that would have to import it — a cycle the layer split
/// removes by construction.
///
/// Everything here is ORDINARY TEXT: the classes and their defaults are the
/// Report's own Haskell, moved verbatim. The primitives they are written over
/// (`Int`, `Bool`, `[]`, `Tuple2`) stay in `RLC.base`, which this module
/// imports.
pub(crate) const RLC_CLASSES: &str = r#"
module RLC.Classes where

import RLC.base;

--  `Bool` is a DATA declaration of this layer, not of the Prelude: `Eq`/`Ord`/
--  `Show` and every `if` need it, and GHC declares it alongside them in
--  `ghc-prim:GHC.Types` (re-exported by `GHC.Internal.Base`). MEASURED: with
--  it left in the Prelude, this module failed with `unknown type name Bool`.
--  Haskell 2010 §6.1.4 gives `Bool` its `Eq`, `Ord`, `Show`, `Enum` and
--  `Read`. rill states the derivation here, at the declaration, which is the
--  only route §4.3.3 gives (a clause names the classes).
data Bool = False | True deriving (Eq, Ord);

--  `type String = [Char]` (§6.1.2) — a synonym this layer declares because
--  `Show String` and `Show Char` are defined against it.
type String = [Char];

--  `Maybe`/`Either` (§6.1.8) are this layer's DATA declarations: `Show`,
--  `Foldable` and every `case` name them, and their `deriving` clauses need the
--  classes below to already exist.
data Maybe a = Nothing | Just a deriving (Eq, Ord);

data Either a b = Left a | Right b deriving (Eq, Ord);

--  `Ratio`/`Rational` are declared HERE because `Integral`/`Real` name them
--  in `Fractional`'s superclass tower. GHC declares `Ratio` in `Data.Ratio`
--  and re-exports it; rill keeps one place for the numeric tower.
data Ratio a = Ratio { __ratioNum :: a, __ratioDen :: a };

type Rational = Ratio Integer;


class Enum a where {
    succ :: a -> a = \ x -> toEnum (fromEnum x + 1);
    pred :: a -> a = \ x -> toEnum (fromEnum x - 1);
    toEnum :: Int -> a;
    fromEnum :: a -> Int;
    --  The four `enumFrom*` methods, WITH the Report's defaults.
    --
    --  §9 writes them over `[fromEnum x ..]`, which needs the `[n..]` surface
    --  rill does not have. The SAME functions are expressed by recursion here:
    --  `enumFromTo x y` is `x : enumFromTo (succ x) y` while `fromEnum x <=
    --  fromEnum y`, and the other three are their `succ`/step forms. MEASURED on
    --  GHC 9.10.3: `enumFromTo @Integer` equals
    --  `map toInteger (enumFromTo @Int …)`, i.e. the `Integer` instance's body
    --  is the same function these defaults denote.
    --
    --  A default that re-enters ITSELF is exactly what these are, and a method
    --  is an ordinary function: the body compiles ONCE into the dictionary
    --  slot's binding (`$fEnumInteger` in GHC) and the recursive reference names
    --  that binding. Under `realtime` that cycle is refused at compile time,
    --  because a DAG has no self-loop; under Haskell 2010 it is legal recursion.
    enumFrom :: a -> [a];
    enumFrom x = x : (enumFrom (succ x));
    enumFromTo :: a -> a -> [a];
    enumFromTo x y = if fromEnum x > fromEnum y then [] else x : (enumFromTo (succ x) y);
    enumFromThen :: a -> a -> [a];
    enumFromThen x y = x : (enumFromThen y (toEnum (fromEnum y + (fromEnum y - fromEnum x))));
    enumFromThenTo :: a -> a -> a -> [a];
    enumFromThenTo x y z =
        if fromEnum x > fromEnum z
        then []
        else x : (enumFromThenTo y (toEnum (fromEnum y + (fromEnum y - fromEnum x))) z);
}

class Num a where {
    (+) :: a -> a -> a;
    (-) :: a -> a -> a;
    (*) :: a -> a -> a;
    negate :: a -> a;
    abs :: a -> a;
    signum :: a -> a;
    --  Haskell 2010 §6.4.1: an integer literal denotes `fromInteger (n ::
    --  Integer)`, so the method's ARGUMENT is the literal's exact `Integer`
    --  and its RESULT is the `Num` type the context demands.
    fromInteger :: Integer -> a;
}

class (Num a, Ord a) => Real a where {
    toRational :: a -> Rational;
}

class (Real a, Enum a) => Integral a where {
    quot :: a -> a -> a;
    rem :: a -> a -> a;
    div :: a -> a -> a;
    mod :: a -> a -> a;
    toInteger :: a -> Integer;
}

class (Num a) => Fractional a where {
    (/) :: a -> a -> a;
    recip :: a -> a;
    --  `fromRational (r :: Rational)`, the `Fractional` companion of
    --  `fromInteger` (Haskell 2010 §6.4.1). Every fractional literal denotes
    --  this application.
    --
    --  Spelled `Ratio Integer` rather than `Rational` in the PRELUDE because
    --  the prelude's own kind check runs before synonyms are registered; the
    --  two spellings are the same type, and a program may write either
    --  (`type Rational = Ratio Integer` is declared below).
    fromRational :: Ratio Integer -> a;
}


--  §6.1.7: `Ordering` derives `Eq`, `Ord` and `Show`.
data Ordering = LT | EQ | GT deriving (Eq, Ord);

class Functor f where {
    fmap :: (a -> b) -> f a -> f b;
    --  GHC 9.10.3 also declares the "fmap-replace" operator here, with the
    --  default `a (fmap-replace) fb = fmap (const a) fb`. It is NOT declared
    --  yet :: the lexer has no token for it (see the operator-token note in
    --  `lexer.rs`). Its only use in GHC's own defaults is the spelling of
    --  `(*>)` below, where the replace IS `fmap (const id) a1` written out.
    --  Declaring the operator is tracked as a separate gap.
}

class (Functor f) => Applicative f where {
    pure :: a -> f a;
    (<*>) :: f (a -> b) -> f a -> f b;
    liftA2 :: (a -> b -> c) -> f a -> f b -> f c;
    --  The first parameter must NOT be spelled `f`: that is the CLASS VARIABLE
    --  here, and shadowing it made the body's `(<*>)` unifiable with no
    --  constructor application ("the argument type is not a constructor
    --  application"), so the dictionary could not be built.
    liftA2 g x y = (<*>) (fmap g x) y;
    (*>) :: f a -> f b -> f b;
    --  GHC 9.10.3 spells this `a1 *> a2 = (id (fmap-replace) a1) <*> a2`, i.e.
    --  it replaces the first action's result with `id` and then applies it — so
    --  the first action RUNS and its result is discarded. `id (fmap-replace) a1`
    --  is exactly `fmap (\_ -> \b -> b) a1`, which is what the body below
    --  writes out, because the replace operator has no token yet.
    (*>) x y = (<*>) (fmap (\_ -> \b -> b) x) y;
    (<*) :: f a -> f b -> f a;
    --  GHC 9.10.3: `(<*) = liftA2 const`. Written as the equivalent
    --  `(<*>) (fmap const x) y`: a default body here binds ONE parameter per
    --  level (the method is `infixl 4`, arity 2), so `liftA2 const x y` would
    --  hand `liftA2` a second argument the fragment cannot take.
    (<*) x y = (<*>) (fmap (\a -> \_ -> a) x) y;
}

class (Applicative m) => Monad m where {
    return :: a -> m a;
    (>>=) :: m a -> (a -> m b) -> m b;
    (>>) :: m a -> m b -> m b;
    --  Haskell 2010 §4.3.2: `fail :: String -> m a`, with the default
    --  `fail s = error s`. Used by the `do` pattern-bind translation (§3.14)
    --  when a bound pattern fails to match (`Just x <- Nothing`).
    fail :: String -> m a;
    --  GHC 9.10.3 class default :: `m >> k = m >>= \_ -> k`.
    (>>) m k = (>>=) m (\_ -> k);
    fail s = error s;
}

class Monoid m where { mempty :: m; mappend :: m -> m -> m; }

class Eq a where {
    (==) :: a -> a -> Bool;
    (/=) :: a -> a -> Bool = \ x -> \ y -> if x == y then False else True;
}

class (Eq a) => Ord a where {
    compare :: a -> a -> Ordering;
    (<) :: a -> a -> Bool = \ x -> \ y -> case compare x y of { LT -> True; _ -> False };
    (<=) :: a -> a -> Bool = \ x -> \ y -> case compare x y of { GT -> False; _ -> True };
    (>) :: a -> a -> Bool = \ x -> \ y -> case compare x y of { GT -> True; _ -> False };
    (>=) :: a -> a -> Bool = \ x -> \ y -> case compare x y of { LT -> False; _ -> True };
    min :: a -> a -> a = \ x -> \ y -> if x <= y then x else y;
    max :: a -> a -> a = \ x -> \ y -> if x <= y then y else x;
    --  THE DEFAULTS ARE THE REPORT'S, transcribed from §6.3.2.
    --
    --  The Report names the two legal anchors in as many words: an `Ord`
    --  instance is created "either with a type-specific `compare` function or
    --  with type-specific `==` and `<=` functions". `(<)` is NOT an anchor, and
    --  using it as one is not an alternative spelling — it is a different
    --  program.
    --
    --  MEASURED on GHC 9.10.3 (`-ddump-simpl`, then run):
    --
    --    instance with `compare`   -> compare/< /<= all answer; runs
    --    instance with `(<=)`      -> compare/< /<= all answer; runs
    --    instance with `(<)` ONLY  -> GHC generates
    --                                   $ccompare = … case $ccompare of …
    --                                 i.e. `compare` calling ITSELF, and the
    --                                 program LOOPS (exit 124 on timeout)
    --
    --  GHC does not route `compare` through `(<)`; it BUILDS `compare` from the
    --  instance's own body, and for a `(<=)`-only instance that body is
    --  `x == y = EQ | x <= y = LT | otherwise = GT`. That is the definition
    --  below, so `compare` reaches the anchor in ONE hop and the chain closes.
    --
    --  The old ordering here (`compare` via `(<)`) is what made a
    --  `(<=)`-only instance — `Ord (Array i e)`, written exactly as §14.6
    --  writes it — re-enter itself: `(<)` -> `compare` -> (default `compare`
    --  via `(<)`) -> `(<)`. MEASURED as `recursive class method `<` for type
    --  `Array``.
    --
    --  The IEEE branch order is still load-bearing: for `Double`, `NaN < x` and
    --  `NaN == x` are both False, so an unordered pair falls through to `GT`.
    --  Measured on GHC 9.10.3: `compare nan 1.0`, `compare 1.0 nan` AND
    --  `compare nan nan` are all `GT`.
    compare x y = if x == y then EQ else if x <= y then LT else GT;
}

class Show a where {
    show :: a -> String;
    --  Haskell 2010 §6.1.2 declares `showList :: [a] -> ShowS` on `Show` itself,
    --  and `Show [a]`'s `show` is `showList xs ""`. rill spells the missing
    --  `ShowS` as a plain `String` result — the concatenation it stands for is
    --  what the kernel performs anyway.
    --
    --  THE DEFAULT is the list rendering, and `Show [a]` inherits it. Only
    --  `Show Char` overrides it (to a quoted string), which is exactly what
    --  makes `show "ab"` be `"ab"` while `show [1,2]` stays `[1,2]`.
    --
    --  The default must NOT be written in the `Show [a]` instance :: doing so
    --  would make EVERY list a candidate for the string form, and the choice has
    --  to come from the ELEMENT's dictionary.
    --
    --  `map show xs` is the ELEMENT dispatch :: each element is rendered by ITS
    --  dictionary (`Show Bool`, `Show Int`, …), which is exactly `showList__` in
    --  GHC (`showList__ shows xs`). `show_list_render` above then only supplies
    --  the brackets and separators over already-rendered text — it never
    --  inspects an element type, so it cannot re-enter this default.
    --
    --  MEASURED against GHC 9.10.3 with -XHaskell2010 (all agreeing) :: --  `show True` = `True`, `show (1::Int)` = `1`, `show 'a'` = `'a'`,
    --  `show "ab"` = `"ab"`, `show ([1,2]::[Int])` = `[1,2]`,
    --  `show [True,False]` = `[True,False]`.
    --
    --  A spine recursion taking the ELEMENT type as a parameter cannot replace
    --  `map show`: its `[b]` is a fresh variable with no instance context, so
    --  `show y` reaches `Show [a]` instead of the element's instance and the
    --  compiler reports `no instance of 'Show' for type '()'`. MEASURED — that
    --  is why the element dispatch goes through `map`, where `a` is still bound,
    --  and the renderer works on the resulting `[String]`, where no class
    --  variable is left.
    showList :: [a] -> String = \ xs -> show_list_render (map show xs);
}
"#;

pub(crate) const DATA_FOLDABLE: &str = r#"
module Data.Foldable (Foldable(foldMap, foldr, foldl, fold, foldMap', foldr', foldl', foldr1, foldl1, toList, null, length, elem, maximum, minimum, sum, product)) where

import RLC.base;
import RLC.Classes;

--  `Foldable` — GHC'S `base` ORGANISATION OF THE REPORT'S LIST FUNCTIONS.
--
--  MEASURED: the words `Foldable` and `Traversable` occur ZERO times anywhere in
--  the Haskell 2010 Report (chapters 1–23, fetched text), and Report §9.1
--  declares `length :: [a] -> Int`, `sum :: Num a => [a] -> a`,
--  `elem :: Eq a => a -> [a] -> Bool` — monomorphic to LISTS. The Report
--  specifies the functions and does not forbid implementing them as class
--  methods; `base-4.8` moved them into `Foldable` and the modern `Prelude`
--  re-exports that class, so GHC 9.10.3 answers `length (Just 3)` even under
--  `-XHaskell2010` (measured: `:info length` is
--  `class Foldable t where … length :: t a -> Int`).
--
--  This project follows the GHC Prelude for the LIBRARY surface, so the class
--  exists here: the Report cannot express `length (Just 3)` at all, and the
--  user asked for GHC's reading. The methods and their DEFAULTS are GHC's,
--  transcribed from `:info Foldable` on 9.10.3; `MINIMAL foldMap | foldr`.
--
--  `foldMap'`, `foldr'`, `foldl'` are the strict variants. They are declared
--  because GHC declares them, and their bodies are the ordinary fold: rill has
--  no separate strictness annotation on a class default, and the value track
--  already forces what a strict fold would.
class Foldable t where {
    foldMap :: (Monoid m) => (a -> m) -> t a -> m;
    foldr :: (a -> b -> b) -> b -> t a -> b;
    foldl :: (b -> a -> b) -> b -> t a -> b;
    fold :: (Monoid m) => t m -> m;
    foldMap' :: (Monoid m) => (a -> m) -> t a -> m;
    foldr' :: (a -> b -> b) -> b -> t a -> b;
    foldl' :: (b -> a -> b) -> b -> t a -> b;
    foldr1 :: (a -> a -> a) -> t a -> a;
    foldl1 :: (a -> a -> a) -> t a -> a;
    toList :: t a -> [a];
    null :: t a -> Bool;
    length :: t a -> Int;
    elem :: (Eq a) => a -> t a -> Bool;
    maximum :: (Ord a) => t a -> a;
    minimum :: (Ord a) => t a -> a;
    sum :: (Num a) => t a -> a;
    product :: (Num a) => t a -> a;
    --  NO DEFAULT BODIES. MEASURED: a default that calls a SIBLING METHOD of
    --  the same class (`toList s = foldr … s`) makes PRELUDE LOADING fail with
    --  `cannot unify Char with [a]` — the sibling call needs a dictionary for a
    --  class variable that is still being solved, so the class cannot be typed
    --  until every such default is gone. Each INSTANCE supplies the methods it
    --  needs; the generic operations are ordinary functions below.
}


--  List folds as ORDINARY definitions: a left fold is a direct recursion, so no
--  three-level λ is needed and no class variable has to be solved from one.
foldrListOnly :: (a -> b -> b) -> b -> [a] -> b;
foldrListOnly f acc xs = case xs of { [] -> acc; y : ys -> f y (foldrListOnly f acc ys) };
foldlOverList :: (b -> a -> b) -> b -> [a] -> b;
foldlOverList f acc xs = case xs of { [] -> acc; y : ys -> foldlOverList f (f acc y) ys };
foldrOverList :: (a -> a -> a) -> a -> [a] -> a;
foldrOverList f acc xs = case xs of { [] -> acc; y : ys -> f y (foldrOverList f acc ys) };

--  GHC 9.10.3's `Foldable` instances (measured: `[]`, `Maybe`, `Either a`,
--  `((,) a)`, `Solo`). `Solo` does not exist in rill, so the four that do are
--  declared here.
--
--  EVERY instance supplies the whole method set, because the class has no
--  defaults (see the note in its body). The bodies are written out per
--  representation, which is also what makes the element type concrete.
instance Foldable [] where {
    foldr f z xs = foldrListOnly f z xs;
    foldMap f xs = foldlOverList (\acc -> \x -> mappend acc (f x)) mempty xs;
    foldl f z xs = foldlOverList f z xs;
    fold xs = foldlOverList (\acc -> \x -> mappend acc x) mempty xs;
    foldMap' f xs = foldMap f xs;
    foldr' f z xs = foldrListOnly f z xs;
    foldl' f z xs = foldlOverList f z xs;
    foldr1 f xs = case xs of { [] -> __fault "empty structure"; y : ys -> foldrOverList f y ys };
    foldl1 f xs = case xs of { [] -> __fault "empty structure"; y : ys -> foldlOverList f y ys };
    toList xs = xs;
    null xs = case xs of { [] -> True; _ -> False };
    length xs = foldlOverList (\n -> \_ -> n + 1) 0 xs;
    elem x xs = foldrListOnly (\y -> \acc -> if x == y then True else acc) False xs;
    maximum xs = case xs of { [] -> __fault "empty structure"; y : ys -> foldlOverList max y ys };
    minimum xs = case xs of { [] -> __fault "empty structure"; y : ys -> foldlOverList min y ys };
    sum xs = foldlOverList (\acc -> \x -> acc + x) 0 xs;
    product xs = foldlOverList (\acc -> \x -> acc * x) 1 xs;
}
instance Foldable Maybe where {
    foldr f z m = case m of { Nothing -> z; Just x -> f x z };
    foldMap f m = case m of { Nothing -> mempty; Just x -> f x };
    foldl f z m = case m of { Nothing -> z; Just x -> f z x };
    fold m = case m of { Nothing -> mempty; Just x -> x };
    foldMap' f m = foldMap f m;
    foldr' f z m = foldr f z m;
    foldl' f z m = foldl f z m;
    foldr1 f m = case m of { Nothing -> __fault "empty structure"; Just x -> x };
    foldl1 f m = case m of { Nothing -> __fault "empty structure"; Just x -> x };
    toList m = case m of { Nothing -> []; Just x -> x : [] };
    null m = case m of { Nothing -> True; Just _ -> False };
    length m = case m of { Nothing -> 0; Just _ -> 1 };
    elem x m = case m of { Nothing -> False; Just y -> x == y };
    maximum m = case m of { Nothing -> __fault "empty structure"; Just x -> x };
    minimum m = case m of { Nothing -> __fault "empty structure"; Just x -> x };
    sum m = case m of { Nothing -> 0; Just x -> x };
    product m = case m of { Nothing -> 1; Just x -> x };
}
instance Foldable (Either a) where {
    foldr f z e = case e of { Left _ -> z; Right x -> f x z };
    foldMap f e = case e of { Left _ -> mempty; Right x -> f x };
    foldl f z e = case e of { Left _ -> z; Right x -> f z x };
    fold e = case e of { Left _ -> mempty; Right x -> x };
    foldMap' f e = foldMap f e;
    foldr' f z e = foldr f z e;
    foldl' f z e = foldl f z e;
    foldr1 f e = case e of { Left _ -> __fault "empty structure"; Right x -> x };
    foldl1 f e = case e of { Left _ -> __fault "empty structure"; Right x -> x };
    toList e = case e of { Left _ -> []; Right x -> x : [] };
    null e = case e of { Left _ -> True; Right _ -> False };
    length e = case e of { Left _ -> 0; Right _ -> 1 };
    elem x e = case e of { Left _ -> False; Right y -> x == y };
    maximum e = case e of { Left _ -> __fault "empty structure"; Right x -> x };
    minimum e = case e of { Left _ -> __fault "empty structure"; Right x -> x };
    sum e = case e of { Left _ -> 0; Right x -> x };
    product e = case e of { Left _ -> 1; Right x -> x };
}
instance Foldable (Tuple2 a) where {
    foldr f z p = case p of { (_, x) -> f x z };
    foldMap f p = case p of { (_, x) -> f x };
    foldl f z p = case p of { (_, x) -> f z x };
    fold p = case p of { (_, x) -> x };
    foldMap' f p = foldMap f p;
    foldr' f z p = foldr f z p;
    foldl' f z p = foldl f z p;
    foldr1 f p = case p of { (_, x) -> x };
    foldl1 f p = case p of { (_, x) -> x };
    toList p = case p of { (_, x) -> x : [] };
    null p = False;
    length p = 1;
    elem x p = case p of { (_, y) -> x == y };
    maximum p = case p of { (_, x) -> x };
    minimum p = case p of { (_, x) -> x };
    sum p = case p of { (_, x) -> x };
    product p = case p of { (_, x) -> x };
}

"#;

pub(crate) const DATA_IX: &str = r#"
module Data.Ix where

import RLC.base;

--  --- Data.Ix (Haskell 2010 §14, chapter "Data.Array") -----------------------
--  THE CLASS lives HERE, not in the Prelude. Measured on GHC 9.10.3: `rangeSize`
--  with no import is `Variable not in scope`, and `import Data.Ix` brings it in.
--  The Prelude does not re-export it, so a program that enumerates or offsets an
--  index imports this module — which is what chapter 14 states.
--
--  `range` enumerates the index set in ROW-MAJOR order (last coordinate
--  fastest), `index` gives an element's flat offset, `inRange` tests membership
--  and `rangeSize` counts the elements — its value is also the required element
--  count of `listArray`. Every offset is an `Int`, so the flat array primitives
--  only ever see integers.

--  Haskell 2010 §19.1: `class Ord a => Ix a`. The SUPERCLASS is not
--  decoration — the derived tuple instance's body compares components
--  (`inRange (l,u) i && inRange (l',u') i'` and, for `index`, arithmetic over
--  `rangeSize`), and §19.2's definition relies on `Ord` being entailed by `Ix`.
--  Without it a body written under `Ix a` had to find `Ord` on its own, which
--  is a lookup rather than the dictionary the context supplies.
class Ord i => Ix i where {
    range :: Tuple2 i i -> [i];
    index :: Tuple2 i i -> i -> Int;
    inRange :: Tuple2 i i -> i -> Bool;
    rangeSize :: Tuple2 i i -> Int;
}

--  THE STANDARD INSTANCES. Chapter 14's `Data.Ix` ships `Int`, `Integer`,
--  `Char`, `Bool`, `Ordering`, the tuples of `Ix` components, and `[]`; rill has
--  the three the array surface actually reaches.
--  1-D indices: `rangeSize` is defined per instance (rather than as a class
--  default over `length (range b)`) so an instance body never has to invoke a
--  sibling method of its own class; `range` itself is the definition of the
--  enumeration, so counting it would be circular in spirit.
instance Ix Int where {
    range b = case b of { (lo, hi) -> if lo > hi then [] else lo : range ((lo + 1, hi)) };
    index b i = case b of { (lo, _) -> i - lo };
    inRange b i = case b of { (lo, hi) -> (lo <= i) && (i <= hi) };
    rangeSize b = case b of { (lo, hi) -> hi - lo + 1 };
}
--  The standard `Ix Integer` instance (Haskell 2010 §Data.Ix). It is not
--  decoration: `default (Integer, Double)` — the list `Ix Integer` shares with
--  every numeric default — sends an UNCONSTRAINED bounds literal
--  (`listArray (0, 1) xs`) to `Integer`, exactly as GHC does, so without this
--  instance the defaulted program could not be written. The bodies are the same
--  equations as `Ix Int`; the element track follows the bounds operand.
instance Ix Integer where {
    range b = case b of { (lo, hi) -> if lo > hi then [] else lo : range ((lo + 1, hi)) };
    -- `index :: Tuple2 i i -> i -> Int` and `rangeSize :: (i, i) -> Int` are `Int`s
    -- by the CLASS's own signatures, while the arithmetic here is `Integer`. GHC
    -- derives both with `fromIntegral` from `Integral Integer`; rill has no
    -- `Integral`, and `fromInteger :: Integer -> Int` is the same narrowing (it
    -- truncates, which is exactly what an `Int` offset means).
    --
    -- The sibling methods are NOT called :: an instance body that re-enters its own
    -- class cannot resolve the second dispatch (there is one dictionary being
    -- built), so `range b` is written out recursively and the bound test as
    -- the field comparison it is.
    index b i = case b of { (lo, _) -> fromInteger (i - lo) };
    inRange b i = case b of { (lo, hi) -> (lo <= i) && (i <= hi) };
    rangeSize b = case b of { (lo, hi) -> fromInteger (hi - lo + 1) };
}

--  2-D indices, row-major over `Tuple2 Int Int`. The instance is SELF-CONTAINED on
--  purpose: the per-coordinate arithmetic is inlined instead of dispatching the
--  `Ix Int` sibling method, so an instance body never depends on instance
--  resolution of its own class (the same class variable would have to be solved
--  twice). `range` builds the grid with `concatMap`/`map` over the two
--  coordinate ranges — ordinary recursion over the `Ix` instance's `range`.
instance (Ix a, Ix b) => Ix (Tuple2 a b) where {
    range b = case b of { ((lo1, lo2), (hi1, hi2)) -> concatMap (\ i1 -> map (\ i2 -> (i1, i2)) (range ((lo2, hi2)))) (range ((lo1, hi1))) };
    index b i = case b of { ((lo1, lo2), (hi1, hi2)) -> case i of { (i1, i2) -> index ((lo1, hi1)) i1 * rangeSize ((lo2, hi2)) + index ((lo2, hi2)) i2 } };
    inRange b i = case b of { ((lo1, lo2), (hi1, hi2)) -> case i of { (i1, i2) -> inRange ((lo1, hi1)) i1 && inRange ((lo2, hi2)) i2 } };
    rangeSize b = case b of { ((lo1, lo2), (hi1, hi2)) -> rangeSize ((lo1, hi1)) * rangeSize ((lo2, hi2)) };
}
"#;

pub(crate) const DATA_ARRAY: &str = r#"
module Data.Array (
    module Data.Ix,
    bounds, array, listArray, elems, assocs, accumArray, ixmap, (!),
    -- THE FLAT STORAGE PRIMITIVES THIS MODULE IS WRITTEN OVER.
    --
    -- §5.2: an export entry may name "an entity that it declares, or that it
    -- IMPORTS from some other module". These are `RLC.base`'s declarations
    -- (`Decl::Builtin`, assembled in Rust), and `Data.Array`'s surface —
    -- `bounds`, `listArray`, `(!)` — is written over them. Naming them is what
    -- makes them reachable through THIS module, one step, exactly as §5.5.2
    -- describes: a program that imports `Data.Array` reaches the operation its
    -- library surface is built on, without importing the representation.
    --
    -- MEASURED why they must be named rather than auto-derived: an omitted
    -- export list exports what the module DECLARES (§5.2), and these are not
    -- `Data.Array`'s declarations — so `arrayFromList` resolved to `Unknown`
    -- from this module and the library's own bodies could not lower.
    arrayFromList, arrayBounds, arrayElems, arrayIndexFlat, arrayUpdate,
    arrayAccum, arrayFromAssocs, arraySeed, arrayFromListChecked,
    -- The buffer bridge: `Array Int Double` <-> `FixedBuffer Double`.
    arrayFromBuffer, bufferFromArray, bufferFromDouble,
    -- The `STArray` wrappers' primitives (`newArray b e`, `readArray`,
    -- `writeArray`, `modifyArray`) are written over these.
    newArrayFlat, newArrayFromListFlat, getBounds, getElems, readArrayFlat,
    writeArrayFlat, modifyArrayFlat
) where
import RLC.base;
import RLC.Internal.ST;
import Data.Ix;

--  ---------------------------------------------------------------------------
--  Data.Array — the constrained language-level array surface.
--
--  IT RE-EXPORTS `Data.Ix` (Haskell 2010 chapter 14). Measured against GHC
--  (`-package array`): a module that writes only `import Data.Array` compiles
--  `rangeSize (1,4)`, because `Data.Array`'s own export list includes
--  `module Ix`. Without the re-export a program had to import both.
--
--  It is written entirely against `Ix` (declared in this prelude), on top
--  of the flat storage primitives (`arrayFromList`, `arrayIndexFlat`,
--  `arrayUpdate`, `arrayAccum`, `arrayFromAssocs`, `arraySeed`, the `STArray`
--  effects, and the buffer bridge).
--
--  OFFSETS for construction/update/accum (`arrayFromAssocs`, `arrayUpdate`,
--  `arrayAccum`) are now resolved BY THE PRIMITIVES against the stored bounds
--  for the two prelude index shapes (`Int`, `Tuple2 Int Int`) — a structural
--  limitation: building an array over a user-defined index type faults
--  "unsupported index type". READS stay language-side, through
--  `checkedOffset`/`(!)`, so user `Ix` instances keep working for `!`
--  and the ST wrappers; only `array`-construction over a non-prelude index
--  shape is out of reach.
--
--  Construction details worth spelling out:
--    * `array`'s unlisted positions are UNDEFINED elements — one shared lazy
--      callable that latches the clean fault "array: undefined array element"
--      when forced (GHC's `undefined`), which makes `array` generic in the
--      element type. Associations are applied in order; a repeated index
--      leaves the last value. `accumArray` seeds every position with its
--      initial value and therefore has no holes.
--
--  `listArray` / `newListArray` follow GHC's lenient construction (no length
--  check): a list SHORTER than `rangeSize` pads the tail with the same shared
--  lazy hole as `array`'s unlisted positions (forcing it faults "array:
--  undefined array element"); a list LONGER than `rangeSize` is silently
--  truncated to the array's size. This is exactly GHC's `arrEleBottom` model
--  shared by `array`, `listArray`, and `newListArray`.
--
--  Fault policy: every CELL reference is bounds-checked, not just the flat
--  offset. `checkedOffset` turns an out-of-range cell into `-1`, which the flat
--  primitives reject with their own clean out-of-range fault — so `!`
--  and every association's index fault instead of wrapping into a neighbouring
--  row (a flat offset cannot tell the storage layer which cell it came from).
--
--  `range` enumerates ROW-MAJOR (last coordinate fastest), which is exactly the
--  order `Ix.index` flattens to, so `indices`/`assocs` and the element list of
--  a 2-D `listArray` all agree.
--  ---------------------------------------------------------------------------

--  --- Immutable arrays ------------------------------------------------------
--  `bounds` and `elems` are plain definitions (not builtins) :: the ST read-backs
--  `getBounds`/`getElems` are the mutable-handle counterparts and stay distinct.

--  Both carry EXPLICIT signatures: without one the inferred parameter type is
--  the numeric fallback, so `arrayBounds` inside the body saw a non-array and
--  typed the bounds as a flat `Tuple2 Int Int` (right by accident for 1-D, wrong
--  for a nested index). With the signature the index type is a signature
--  variable, which never solves an `Ix` instance — a caller that indexes with
--  `bounds a` therefore routes to the array definition, never to a bogus
--  `Ix Int` method.
bounds a :: Array i e -> Tuple2 i i = arrayBounds a;
elems a :: Array i e -> [e] = arrayElems a;

--  TWO NAMES, TWO ROLES — exactly GHC's split:
--
--      (!)   :: Ix i => Array i e -> i -> e   -- the accessor (element)
--      index :: Ix a => Tuple2 a a -> a -> Int  -- the `Ix` METHOD (offset)
--
--  They used to share the name `index`, so a call had to GUESS which one was
--  meant from its first argument's type. That guess degenerates whenever the
--  argument type still carries variables: `Array i e` before `i`/`e` are solved
--  bound the element type to the index type and produced "no instance of Ix
--  for type Double". Nothing guesses now — `!` is the accessor and `index` is
--  the class method, so each call's meaning is structural.
--
--  The offset is computed by `checkedOffset` (the PRIMITIVE `arrayBounds`, not
--  the `bounds` definition: a plain definition is lowered through its
--  (polymorphic) scheme, so its index type would stay a variable and the
--  METHOD dispatch would be lost).
(!) a ix :: Ix i => Array i e -> i -> e = arrayIndexFlat a (checkedOffset (arrayBounds a) ix);

--  `checkedOffset bounds ix`: the flat offset of `ix`, or `-1` when the cell is
--  outside the bounds. Every flat primitive rejects a negative offset, so an
--  out-of-range CELL takes the same clean fault channel as an out-of-range flat
--  offset. Without the check a 2-D cell such as `(0, 3)` in a 3x3 grid would
--  compute the in-range offset `3` and silently read the next row's first
--  element — a wrapped read the storage layer cannot detect, because a flat
--  offset carries no information about the cell it came from.
checkedOffset b ix :: Ix i => Tuple2 i i -> i -> Int = if inRange b ix then index b ix else -1;

--  Lenient constructor (GHC-faithful) :: a list SHORTER than `rangeSize` pads
--  the tail with the shared lazy hole (forcing it faults "array: undefined
--  array element"); a list LONGER than `rangeSize` is silently truncated.
--  `arrayFromListChecked` carries the pre-computed size to the interpreter,
--  which pads or truncates.
listArray b es :: Ix i => Tuple2 i i -> [e] -> Array i e = arrayFromListChecked b (rangeSize b) es;

--  `array assocs`: every unlisted position is ONE SHARED lazy hole whose
--  FORCE latches the clean fault "array: undefined array element" (GHC's
--  `undefined` for unlisted positions — not a `0.0` fill). Associations are
--  applied in order; a repeated index leaves the last value.
--
--  OFFSETS ARE COMPUTED IN THE LANGUAGE, exactly as `Data.Array.Base` does it
--  (measured against array-0.5.8.0):
--
--      array (l,u) ies = let n = safeRangeSize (l,u)
--                        in unsafeArray (l,u) [(safeIndex (l,u) n i, e) | (i,e) <- ies]
--
--  `safeIndex` calls the `Ix` method `index` through its DICTIONARY, so the
--  primitive receives `[(Int, e)]` and never inspects the bounds' shape. The
--  bounds travel only so the array can STORE them.
--
--  rill used to pass `[(i, e)]` and let the interpreter infer the flat offsets
--  from the bounds shape, which worked only for `Int` and `Tuple2 Int Int`: a
--  user `Ix` instance (or any type with two fields, such as `Idx Double
--  Double`) faulted with "unsupported index type". The two shapes are not
--  distinguishable by value, so no inference can be correct.
array b xs :: Ix i => Tuple2 i i -> [Tuple2 i e] -> Array i e = arrayFromAssocs b (rangeSize b) (map (\ p -> (checkedOffset b (fst p), snd p)) xs);

--  `accumArray f init assocs`: seed every position with `init`, then fold the
--  associations in order (`f old new`). `arraySeed` fills all positions, so
--  an `accumArray` has no holes. The flat offset comes from `index`, as above.
accumArray f init b xs :: Ix i => (e -> (e -> e)) -> e -> Tuple2 i i -> [Tuple2 i e] -> Array i e = arrayAccum (arraySeed b (rangeSize b) init) f (map (\ p -> (checkedOffset b (fst p), snd p)) xs);

--  `(//)` — apply (index, value) associations, last wins, source untouched.
--  `Data.Array.Base` computes the offsets in the language too, by calling
--  `safeIndex (l,u) (numElements arr) i`, so the primitive again receives
--  `[(Int, e)]` and never inspects the stored bounds' shape.
update a xs :: Ix i => Array i e -> [Tuple2 i e] -> Array i e = arrayUpdate a (map (\ p -> (checkedOffset (arrayBounds a) (fst p), snd p)) xs);

--  `accum f` — fold associations into an existing array.
accum f a xs :: Ix i => (e -> (e -> e)) -> Array i e -> [Tuple2 i e] -> Array i e = arrayAccum a f (map (\ p -> (checkedOffset (arrayBounds a) (fst p), snd p)) xs);

indices a :: Ix i => Array i e -> [i] = range (arrayBounds a);

assocs a :: Ix i => Array i e -> [Tuple2 i e] = map (\ ix -> (ix, a ! ix)) (indices a);

--  §14.6 spells both instances over `assocs`, and `assocs` is the list of
--  (index, value) PAIRS — so the comparison is lexicographic over those pairs,
--  NOT "bounds first, then elements".
--
--      instance (Ix a, Eq b)  => Eq (Array a b)  where  a ==  a' =  assocs a ==  assocs a'
--      instance (Ix a, Ord b) => Ord (Array a b) where  a <= a' =  assocs a <= assocs a'
--
--  The two rules DISAGREE, and the difference is observable — measured on two
--  arrays whose first index matches but whose values differ:
--
--      a: bounds (0,0)-(0,0), elems [9]      assocs a = [(0,9)]
--      b: bounds (0,0)-(0,1), elems [1,0]    assocs b = [(0,1),(1,0)]
--      §14.6 (assocs):   a <= b  is FALSE      — (0,9) > (0,1)
--      bounds-first:     a <= b  is TRUE       — bounds (0,0) < (0,1)
--
--  `Eq` happens to agree either way (the indices are part of the pairs), but
--  `Ord` does not, so `compare`, `(<)`, `max` and `min` all answered backwards
--  for arrays of different shapes.
instance (Ix i, Eq e) => Eq (Array i e) where {
    (==) a b = assocs a == assocs b;
};
--  The ANCHOR is `compare`, not `(<=)`.
--
--  Haskell 2010 §6.3.2 names exactly two legal anchors for an `Ord` instance: a
--  type-specific `compare`, or type-specific `==` and `<=`. `(<=)` alone IS one
--  of them — but only for an implementation that derives `compare` FROM it, as
--  GHC does (`$ccompare` is built from the instance's own body: measured,
--  `case <= $fOrdInt a b of …`). Here `(<=)` is a DEFAULT that routes through
--  `compare`, so supplying `(<=)` alone leaves `compare` reaching for `(<=)` and
--  `(<=)` reaching back for `compare`: MEASURED as
--  ``recursive class method `<` for type `Array` ``.
--
--  `compare` is therefore the spelling that closes the loop in this
--  implementation, and it is the Report's first anchor. The comparison itself is
--  §14.6's: `assocs` compares the bounds first (they are the list's leading
--  INDICES) and then the elements, which is why the bounds are part of the
--  value's order.
instance (Ix i, Ord e) => Ord (Array i e) where {
    compare a b = compare (assocs a) (assocs b);
};

--  `ixmap b f a`: reindex — the result is indexed by `Tuple2 i i`, and position
--  `ix` takes `a`'s element at `f ix`. TWO `Ix` instances are in play, one per
--  index type.
ixmap b f a :: (Ix i, Ix j) => Tuple2 i i -> (i -> j) -> Array j e -> Array i e = arrayFromList b (map (\ ix -> a ! (f ix)) (range b));

--  --- Mutable arrays (ST) ---------------------------------------------------
--  The wrappers compute the flat offset with `Ix.index` on the handle's own
--  bounds (`getBounds`) and then call the corresponding `…Flat` effect.

--  GHC's signatures quantify `s` ONCE over the whole arrow
--  (`newArray :: Ix i => (i,i) -> e -> ST s (STArray s i e)`), so the region
--  variable of the argument and of the result is the SAME `s` — an implicit
--  signature variable here, not a nested `forall s.` (which would be a fresh
--  rigid `s` per position and is rejected under the general rank-N rules).
newArray b e :: Ix i => Tuple2 i i -> e -> ST s (STArray s i e) = newArrayFlat b (rangeSize b) e;

--  Lenient, like `listArray`: a short list pads the tail with the shared lazy
--  hole; a long list is silently truncated to `rangeSize`.
newListArray b es :: Ix i => Tuple2 i i -> [e] -> ST s (STArray s i e) = newArrayFromListFlat b (rangeSize b) es;

readArray arr ix :: Ix i => STArray s i e -> i -> ST s e = getBounds arr >>= (\ b -> readArrayFlat arr (index b ix));

writeArray arr ix v :: Ix i => STArray s i e -> i -> e -> ST s () = getBounds arr >>= (\ b -> writeArrayFlat arr (index b ix) v);

modifyArray arr ix f :: Ix i => STArray s i e -> i -> (e -> e) -> ST s () = getBounds arr >>= (\ b -> modifyArrayFlat arr (index b ix) f);
"#;

/// The IMPLICIT import list: every `import` a rill module gets without writing
/// one, in order. `primitives` comes first because the others may name what it
/// introduces.
///
/// The entries are ordinary [`Import`]s — this list is what the compiler
/// SUPPLIES, and that is the only sense in which they are implicit. GHC names
/// the same mechanism `ImplicitPrelude` / `NoImplicitPrelude`.
/// EVERY MODULE THE COMPILER CARRIES, in dependency order.
///
/// This is a REGISTRY, not an import list: it says which modules exist and what
/// each depends on. A module reaches another only through an `import` edge
/// (`ModuleInfo::imports`), and §5.6.1 gives exactly ONE module to every
/// compilation unit.
///
/// It used to be called `implicit_imports`, and that name caused real damage:
/// six call sites read it as "what a module gets for free", so `Compiler`,
/// `lazy-prelude` and `Rill` arrived in every program's scope — and
/// `Data.Array` could not be added at all without also becoming implicit.
/// MEASURED consequence of the confusion: `map` used as a VALUE was `unknown
/// identifier`, because `Compiler` declared it and `prelude` did not re-export
/// it.
/// The COMPILER's base module: the lifted types and the primitives the Prelude
/// is written over (`__gcd`, `__integer_magnitude_bytes`, the arithmetic
/// kernels) and the seeded shapes.
///
/// A program cannot import it: a module names only what it imported and the
/// Prelude re-exports nothing `__`-prefixed (Haskell 2010 §5.2). The name is
/// `RLC.base` — the compiler's own root namespace — so no user spelling can
/// collide with it.
/// The marker a §5.2 RE-EXPORT entry carries in [`ModuleInfo::exports`].
///
/// The list holds one `String` per entry, so a re-export has to be told apart
/// from a declared name. The prefix cannot be spelled by a Haskell identifier
/// (`#` is not one), so no program or module text can produce it by accident.
pub const REEXPORT_PREFIX: &str = "module:#";

/// A §5.2 re-export entry for `module M` — see [`REEXPORT_PREFIX`].
pub fn reexport_entry(module: &str) -> String {
    format!("{REEXPORT_PREFIX}{module}")
}

/// The `ST` FAMILY's module — `ST`, `STRef`, `STArray` and their instances.
///
/// GHC keeps these in `ghc-internal:GHC.Internal.ST` and `GHC.Internal.STRef`
/// (measured: `:info ST` and `:info STRef` both answer `Defined in
/// 'ghc-internal-9.1003.0:GHC.Internal.ST…'`), reachable from a program only
/// through `Control.Monad.ST` / `Data.STRef`. rill's counterpart is this
/// module: the TYPES live here rather than in the Prelude, so `ST s a` has one
/// owner and the region parameter has one place to be declared.
///
/// It sits ABOVE `RLC.base`, because `State#` — the token `ST` threads — is
/// declared there, and `Data.Array` above it, because `runSTArray` freezes into
/// an `Array`.
pub const INTERNAL_ST_MODULE: &str = "RLC.Internal.ST";

pub const COMPILER_MODULE: &str = "RLC.base";

/// The UNLIFTED primitives' module: `Int#`, `Double#`, `Char#` and the rest.
///
/// The bottom of the dependency graph — it declares nothing another module
/// supplies — and, like [`COMPILER_MODULE`], unreachable from a program.
pub const UNLIFTED_MODULE: &str = "RLC.prim";

/// The NAMES of the compiler-owned modules — a set that does NOT depend on the
/// evaluation mode.
///
/// Only the Prelude's CONTENT varies by mode (`prelude_sections`); which modules
/// exist does not. A question of the form "is this name compiler-supplied?"
/// therefore needs no [`Mode`], and asking for one made every such site demand a
/// mode the environment does not store.
/// Which modules the compiler owns — STATIC, and the same in every mode.
///
/// The mode does not select modules; it selects the Prelude's CONTENT
/// (`prelude_sections`). Deriving this set from one arbitrary mode would state
/// a fact about that mode rather than about the compiler, which is why it is
/// written out: `compiler_modules` must agree with it, and a name added to one
/// place has to be added to the other.
/// What a compilation unit receives WITHOUT writing an `import`.
///
/// §5.6.1 names exactly one module:
///
/// > The `Prelude` module is imported automatically into all modules as if by
/// > the statement `import Prelude`, if and only if it is not imported with an
/// > explicit import declaration.
///
/// `Complete` mode substitutes `lazy-prelude`, which extends it with `from`;
/// that is rill's choice of WHICH module plays that role, not a second one.
///
/// # rill EXTENSION: `Rill`
///
/// Rill is also a signal-processing platform, and its FFI catalog (`sine`,
/// `square`, `lowpass`, `eq_parametric`, …) is not expressible in Haskell 2010 —
/// there is no `foreign` catalog in the Report at all. Those names are needed by
/// ordinary programs, so the catalog is imported automatically too.
///
/// This is an EXTENSION, not a reading of §5.6.1, and it is recorded as one
/// here because the alternative is worse: an implicit name is at least VISIBLE
/// at this list, while the previous arrangement stated the same fact in
/// `infer`'s import loop where nothing named it.
///
/// The proper form — a named module the program imports explicitly
/// (`import Rill`), with `rill-lang` shipping no catalog at all —
/// needs the catalog moved OUT of this crate. `rill-sampler`/`rill-fft`/
/// `rill-lofi` already depend on `rill-lang`, so the catalog cannot live there,
/// and moving it is a separate change.
/// The Prelude additions that only a LAZY program may have.
///
/// `from` is an infinite lazy list. Under [`Mode::Realtime`] recursion is banned
/// outright (an eager recursive producer is an unbounded loop), so a Strict
/// program must not receive the name at all — not even a definition it never
/// calls, because the ban is a property of the whole program it compiles.
/// [`Mode::Complete`] evaluates lazily, so it gets this module too.
///
/// This is why the choice is made HERE, at environment construction, rather
/// than by excusing a prelude definition from `check_recursion`: an exemption
/// would make `Mode::Realtime` mean "recursion is banned in user code", which is
/// not its contract.
/// The recursive half of §9, as the LAST section of the Complete Prelude.
///
/// NOT a module: it has no header and no export list, because it is part of
/// `prelude` — one module, whose content depends on the mode. Its definitions
/// are the four §9 functions that cannot be written without recursion.
///
/// These bodies are the only recursive definitions in the whole Prelude, and
/// `check_recursion` sees them like any other definition: the exemption that
/// used to cover everything the Prelude declared is gone.
pub(crate) const PRELUDE_RECURSIVE: &str = r#"
--  `from n` — the infinite list [n, n+1, …] (§9.1 declares it through
--  `enumFrom`; the spec is `from n = cons n (from (n + 1))`).
--  THE SIX `Int` SIGNATURES §9 REQUIRES.
--
--  The Report's own preamble: "To reduce the occurrence of unexpected
--  ambiguity errors, and to improve efficiency, a number of commonly-used
--  functions over lists use the `Int` type rather than using a more general
--  numeric type, such as `Integral a` or `Num a`. These functions are: take,
--  drop, !!, length, splitAt, and replicate."
--
--  Written OUT because an unsigned definition infers the general type instead
--  (`take :: Ord a, Num a => a -> [a] -> [a]`), which the Report explicitly
--  avoids — and which also made the definition look CLASS-CONSTRAINED, so every
--  call was rejected with "cannot use class-constrained definition `take`
--  without applying it". MEASURED on GHC 9.10.3: `take :: Int -> [a] -> [a]`,
--  `drop :: Int -> [a] -> [a]`, `splitAt :: Int -> [a] -> ([a], [a])`,
--  `replicate :: Int -> a -> [a]`.
--  `from` is NOT a Haskell 2010 name (measured: `:i from` is `Not in scope`),
--  so the Report's `Int` list above does not apply to it. rill's signal values
--  are `Double`, and every program in the suite calls `from 1.0`, so the count
--  is `Double` — an extension, stated explicitly instead of inferred so it
--  cannot pick up a `Num a` context and look class-constrained.
from :: Double -> [Double];
from n = n : from (n + 1);

--  `take n xs` — the first `n` elements (§9.1).
take :: Int -> [a] -> [a];
take n xs = if n <= 0 then [] else case xs of { [] -> []; (y : ys) -> y : take (n - 1) ys };

--  `drop n xs` — what remains after the first `n` (§9.1).
drop :: Int -> [a] -> [a];
drop n xs = if n <= 0 then xs else case xs of { [] -> []; (_ : ys) -> drop (n - 1) ys };

--  `reverse` — the list backwards (§9.1). The accumulator keeps the recursion
--  in tail position, which is what makes it usable on a long spine.
reverse xs = rev_go xs [];
rev_go acc [] = acc;
rev_go acc (y : ys) = rev_go (y : acc) ys;
"#;

/// Inline catalog of foreign builtin declarations auto-registered into
/// [`TypeEnv::foreign_sigs`] (and their record `data` types into
/// [`TypeEnv::data_types`]). Programs resolve these names without a
/// user-written `foreign` per program — the single signature source since
/// the legacy `BuiltinSig` machinery was removed (SP-3b Task 12).
///
/// Scope note: signal-input builtins are listed here so a program can apply
/// them to a signal value directly — `onepole 200.0 0.7 buf` applies the
/// partial application to the buffer. The record-param builtins
/// (`eq_parametric`/`dry_wet`) declare their record configs here too
/// ([`crate::types::ffi::ffi_sig_from_typeexpr`] resolves the record type).

/// THE BUFFER CLASS LAYER (`Rill.Classes`) — a rill EXTENSION, not Haskell 2010.
///
/// `Buffer` is the class of a BLOCK of samples. Haskell 2010 has no such type,
/// just as it has no `sine`, so this belongs to the same layer as the signal
/// vocabulary in `Rill` rather than to the Prelude: a program that works with
/// buffers imports `Rill`, and `Rill` re-exports this module.
///
/// The class lives ABOVE the primitives (`RLC.base` declares `FixedBuffer` and
/// `Tape`) and BESIDE the base class layer (`RLC.Classes`), exactly the position
/// GHC gives a library class that a library module re-exports.
///
/// WHY IT IS NOT `class Buffer b` ANY MORE: the class variable stands for a TYPE
/// CONSTRUCTOR (`FixedBuffer`, `Tape`), because a buffer is a CONTAINER — one
/// block of `e`s, like `[]` is a list of `a`. A class over `*` could only mark
/// whole types (`Buffer (FixedBuffer Double)`), which cannot express a method
/// that works at every element type, and `instance Buffer (FixedBuffer a)` is
/// not a legal instance head in a higher-kinded class (§4.3.2 wants `T t1 … tn`
/// with `T` not a variable).
///
/// MEASURED: `class Buffer f` + `instance Buffer FixedBuffer` with a method
/// mentioning `f a` type-checks and calls correctly, while the old
/// `class Buffer b` + `instance Buffer (FixedBuffer a)` shape is rejected as an
/// illegal instance declaration once the class is higher-kinded.
pub(crate) const RILL_CLASSES: &str = r#"
module Rill.Classes where

--  The buffer TYPES are `RLC.base`'s declarations (`FixedBuffer`, `Tape` are
--  type constructors the registry records), so this layer imports it: §5.3
--  wants an imported entity in scope by name, and an instance head NAMES the
--  type it is for.
import RLC.base;

--  THE BUFFER CLASS. A block of samples is a VALUE, but it is not a NUMBER:
--  `b + b`, `negate b`, `abs b` and `5 :: FixedBuffer Double` are type errors,
--  because the only element-wise `Eq`/`Ord` a block could invent is not the
--  structural one its instances provide.
--
--  Operations over a block are therefore CONTAINER operations — the same
--  category as `fmap` over a list — and they are emitted by the lowering as
--  whole-block instructions (`ValueBufferBin`/`ValueBufferUn`), which run
--  `rill-core`'s vector kernels. Nothing here is reached through a scalar
--  class method, so a buffer cannot be spelled into an arithmetic expression
--  and cannot disagree with `Eq`.
--  ONE method carries the block's own algebra: `bufferZip` applies a SCALAR
--  binary function to two blocks element by element. It is the container
--  operation (`liftA2`'s shape), which is why the class variable is the
--  constructor `f`, not a whole type: `bufferZip (\a -> \b -> a + b) x y`
--  works at every element type, and the SCALAR function is an ordinary
--  `e -> e -> e` — the same one a `Double` would take.
--
--  Declaring the method is also what makes the class variable HIGHER-KINDED:
--  `ClassInfo::arity` is inferred from the method signatures (`f a` -> 1), and a
--  method-less class would be kind `*` and could not be instanced at
--  `FixedBuffer` (MEASURED: "`Buffer` expects a type constructor of kind `*`,
--  but `FixedBuffer` has kind `* -> *`").
class Buffer f where {
    bufferZip :: (a -> a -> a) -> f a -> f a -> f a;
}

instance Buffer FixedBuffer where { }

--  `Tape` is the SECOND buffer type: a block whose physical storage is
--  rill-core's heap-backed `TapeLoop` (a circular buffer with large capacity)
--  rather than a signal region page. It is a `Buffer` for the same reason
--  `FixedBuffer` is — both are blocks of samples — and for the same reason it
--  is NOT a `Num`/`Fractional`.
instance Buffer Tape where { }

"#;

pub(crate) const BUILTIN_FOREIGN_DECLS: &str = r#"
--  THE BUFFER CLASS, re-exported (§5.2 form 3) so a program that imports
--  `Rill` for `sine` also gets `Buffer` — one import for the signal extension.
--  `bufferFromDouble` is the named `Double -> FixedBuffer Double` constructor
--  (OD-69), so it belongs to the same signal surface; §5.2 lets an export list
--  name an entity the module imports from `RLC.base`.
module Rill (module Rill.Classes, bufferFromDouble, smooth, bufferAdd, bufferSub, bufferMul, bufferDiv, atan2) where
import RLC.base;
import Rill.Classes;

foreign sine : Double -> Double -> Double -> FixedBuffer Double;
foreign saw : Double -> Double -> Double -> FixedBuffer Double;
foreign square : Double -> Double -> Double -> FixedBuffer Double;
foreign triangle : Double -> Double -> Double -> FixedBuffer Double;
--  A noise COLOUR is the identity of a generator, not a parameter — the same
--  way `sine`/`saw`/`square`/`triangle` are four names rather than one
--  oscillator with a waveform argument. Measured before: `noise 1.0 0.5` meant
--  pink noise because the colour was `p[0]`, which forced the colour into the
--  construction-time parameter list.
foreign noise : Double -> FixedBuffer Double;
foreign noise_pink : Double -> FixedBuffer Double;
foreign noise_brown : Double -> FixedBuffer Double;
foreign ay38910 : Double -> Double -> FixedBuffer Double;
foreign sampler : Double -> Double -> Double -> Double -> Double -> FixedBuffer Double;

foreign integrator : FixedBuffer Double -> FixedBuffer Double;
foreign leaky_integrator : Double -> FixedBuffer Double -> FixedBuffer Double;
foreign onepole : Double -> FixedBuffer Double -> FixedBuffer Double;
foreign moog : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign lowpass : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign highpass : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
--  A filter TYPE is the identity of the filter, exactly as `lowpass` and
--  `highpass` already were. The seven names replace `biquad <type> cutoff q
--  gain`, whose leading number selected the same variants.
foreign biquad : Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign bandpass : Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign notch : Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign peak : Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign lowshelf : Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign highshelf : Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign delay : Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign distortion : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign limiter : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign graphic_eq : Double -> FixedBuffer Double -> FixedBuffer Double;
foreign spectralgate : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign spectraldelay : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign convolver : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign analog_moog : Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign lofi : Double -> Double -> Double -> Double -> Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
foreign eq_parametric : EqConfig -> FixedBuffer Double -> FixedBuffer Double;

data EqBand = EqBand { freq :: Double, q :: Double, gain_db :: Double, band_type :: Int } deriving (Eq, Ord);
data EqConfig = EqConfig { bands :: [EqBand] } deriving (Eq, Ord);

"#;

/// Parse an `instance C T where { <template> }` source fragment and build the
/// [`InstanceInfo`]. Used by superclass auto-derivation.
///
/// `from_prelude` copies the provenance of the instance the template derives
/// from: a `Monad` instance declared in a prelude yields trusted superclass
/// templates, while a user `Monad` instance yields templates that
/// [`validate_instances`](crate::types::infer::validate_instances) checks like
/// any user body.
///
/// `owner` is the module the generated body BELONGS to (§5.5.2): the template is
/// parsed here, so its references are adopted by that module before the body is
/// stored. Without it a generated body's names have no scope, and a lambda
/// inside one captures them as free variables instead of dispatching them.
///
/// `context` is the constraint text a derived instance needs when its body
/// calls the class on a PARAMETER: `Show (Tuple2 a b)`'s `show` calls `show` on
/// `a` and `b`, so the instance is `Show a, Show b => Show (Tuple2 a b)` — the
/// dictionary is a FUNCTION of the component dictionaries (GHC:
/// `$fShowTuple2 :: Show a -> Show b -> Show (a, b)`).
///
/// The constraints are PARSED from the generated text rather than assembled
/// here, so the registry records exactly what a written instance would record.
fn instance_from_template_with(
    ty: &str,
    class: &str,
    bodies: &str,
    head_args: &[String],
    context: &str,
    from_prelude: bool,
    owner: ModuleId,
) -> InstanceInfo {
    let head = if head_args.is_empty() {
        ty.to_string()
    } else {
        let joined: String = head_args
            .iter()
            .map(|h| h.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        format!("({} {})", ty, joined)
    };
    // A MULTI-constraint context is written `(Show a, Show b) => …`; without
    // the parentheses the parser reads `Show a` as the whole context and `,` as
    // a declaration separator (measured: every instance then failed to parse
    // and the registry lookup panicked).
    let context = if context.is_empty() {
        String::new()
    } else if context.contains(',') {
        format!("({context}) => ")
    } else {
        format!("{context} => ")
    };
    let src = format!("instance {context}{class} {head} where {{ {bodies} }}; main = ();");
    let toks = crate::lexer::tokenize(&src);
    debug_assert!(toks.is_ok(), "derived instance template must lex");
    let program = crate::parser::parse(&toks.ok().unwrap(), src.as_bytes());
    debug_assert!(program.is_ok(), "derived instance template must parse");
    // DESUGAR, like every other path that turns instance TEXT into a
    // declaration. `method_bodies` is produced by the clause merge (§4.4.3's
    // Translation), so a template read straight from the parser has NONE —
    // measured, every tuple's `Show` registered with an empty method table and
    // `show (1, 2, 3)` reported "no instance of `Show` for type `Tuple3`".
    let mut parsed = program.ok().unwrap();
    // The template is DESUGARED for its `method_bodies`, and then ADOPTED by
    // the module the instance lives in: this text is that module's generated
    // `deriving` output (§4.3.3), so its references denote entities that module
    // names. Leaving them unstamped made every derived body's `==` a free
    // variable at lowering (`show (1.0, 2.0)` reported "unknown `show`").
    crate::desugar::desugar_program(&mut parsed, owner)
        .expect("a derived instance template must desugar");
    parsed.adopt(owner);
    let decls = parsed.decls;
    let inst = decls
        .iter()
        .find(|d| matches!(d, Decl::Instance { .. }))
        .cloned()
        .unwrap();
    let Decl::Instance {
        head,
        ty,
        head_args,
        method_bodies,
        constraints,
        ..
    } = inst
    else {
        unreachable!("derived instance template produced an instance")
    };
    let mut methods: HashMap<String, (Vec<String>, Expr)> = HashMap::new();
    for (mname, body) in method_bodies {
        // The bindings ARE the body's leading λ-nest (Haskell 2010 §4.4.3.1),
        // so they are read off it; there is no second list to copy.
        let bindings = lambda_param_names(&body, usize::MAX);
        methods.insert(mname.clone(), (bindings, body));
    }
    InstanceInfo {
        class: class.to_string(),
        head,
        ty,
        constraints,
        head_args,
        // A derived template is declared FOR ONE concrete type, so its head
        // names that type rather than quantifying over parameters.
        head_quantified: false,
        methods,
        // A template-derived instance has a real body, so it is not a primitive.
        primitive: false,
        from_prelude,
        owner,
    }
}

/// The `i`-th type parameter of a generated tuple instance, as the name a
/// signature spells it by.
///
/// A plain `a`-family name: the template is PARSED, so the spelling has to be a
/// source identifier the lexer accepts. `$` (which lowering uses for its own
/// generated bindings) is rejected by the lexer — measured: `unexpected
/// character `$``. A user cannot collide with it because the template's scope
/// is the instance head alone.
fn placeholder_name(i: usize) -> String {
    const NAMES: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    // Above 26 parameters a numbered tail keeps the names distinct.
    match NAMES.get(i.saturating_sub(1)) {
        Some(n) => n.to_string(),
        None => format!("t{i}"),
    }
}

/// The `Eq`/`Ord` body text a `deriving` clause produces for `name`.
///
/// ONE constructor: compare each field in order and chain the results, so the
/// comparison DELEGATES to the field's own instance. Several constructors:
/// compare the tags first, then the payload of the matching pair.
///
/// The generated text is ordinary source, so it takes the ordinary pipeline —
/// there is no second notion of "derived" at run time.
/// The `show` body a `deriving Show` clause produces (Haskell 2010 §4.3.3):
/// the constructor name followed by its fields rendered by their own `show`,
/// separated by spaces. Nullary constructors render as their name.
fn generated_show_body(info: &DataInfo) -> String {
    let mut arms: Vec<String> = Vec::new();
    for ctor in info.constructors() {
        let vars: Vec<String> = (0..ctor.fields.len())
            .map(|i| placeholder_name(i + 1))
            .collect();
        let pat = if vars.is_empty() {
            ctor.name.clone()
        } else {
            format!("{} {}", ctor.name, vars.join(" "))
        };
        let mut expr = format!(
            "\"{}\"",
            ctor.name.replace('\\', "\\\\").replace('"', "\\\"")
        );
        for v in &vars {
            expr = format!("({expr} ++ (\" \" ++ show {v}))");
        }
        arms.push(format!("({pat}) -> {expr}"));
    }
    format!("show p = case p of {{ {} }};", arms.join("; "))
}

fn generated_eq_ord_body(name: &str, class: &str, info: &DataInfo) -> String {
    let ctors = info.constructors();
    let arity = ctors.first().map(|c| c.fields.len()).unwrap_or(0);
    let _ = arity;
    // PAYLOAD VARIABLES ARE SOURCE IDENTIFIERS.
    //
    // The template is PARSED and lexed like any other source, so every name in
    // it has to be a spelling the lexer accepts. `$` is not one — measured:
    // `unexpected character `$`` — and the previous `$f{i}` spelling made EVERY
    // generated body fail to lex, so `deriving (Eq)` silently produced an
    // instance with no methods (a `None` from `derived_bodies`, never a
    // diagnostic). `placeholder_name` already states this rule; using it here is
    // what makes the generated text real source.
    // TWO SIDES, TWO NAME RANGES.
    //
    // `Eq`/`Ord` compare the LEFT operand's field with the RIGHT operand's
    // field, so the two patterns must bind DIFFERENT names. Using one range for
    // both made `(Some a, Some a) -> a == a` — a tautology that answered `True`
    // for every pair of payloads (MEASURED: `Some 1.0 == Some 2.0` was `True`).
    // The right side continues the same alphabet (`a`… against `n`…), so the
    // two ranges never meet.
    // `placeholder_name` is 1-BASED (its 0th slot would be the subtract
    // underflow), so the index must be `i + 1`. Mapping `(0..n)` straight
    // through handed BOTH fields the same name — measured on
    // `data [a] = [] | a : [a]`: `(a : a)` instead of `(a : b)`, which made the
    // generated `Eq` compare the head with itself and the `Ord` fold `compare a
    // a` for the tail. The single-field case (`Maybe`, `Either`) hid it, because
    // one name is all it needs.
    let left_vars = |n: usize| -> Vec<String> { (0..n).map(|i| placeholder_name(i + 1)).collect() };
    let right_vars = |n: usize| -> Vec<String> {
        (0..n)
            .map(|i| format!("q{}", placeholder_name(i + 1)))
            .collect()
    };
    // THE CONSTRUCTOR PATTERN, in the spelling the PARSER accepts.
    //
    // `C a b` is prefix application, which is right for every ordinary
    // constructor. `:` is the exception: Haskell 2010 §3.5 gives the list
    // constructor INFIX syntax, and the parser has no prefix form for it —
    // measured: `(: a b)` is `expected a pattern, found Colon`, while `(a : b)`
    // parses. Without this the whole generated body failed to lex/parse, so
    // `data [a] = [] | a : [a] deriving (Eq, Ord)` (§6.1.3) produced an instance
    // with NO methods.
    //
    // A NULLARY constructor is its own pattern (`True`, `[]`), which needs no
    // parentheses here: every pattern below is wrapped by its caller.
    let ctor_pattern = |ctor: &ConstructorInfo, vars: &[String]| -> String {
        if vars.is_empty() {
            ctor.name.clone()
        } else if ctor.name == ":" && vars.len() == 2 {
            // `:` has INFIX syntax only (Haskell 2010 §3.5); `(: a b)` does not
            // parse.
            format!("{} : {}", vars[0], vars[1])
        } else if ctor.name.starts_with("(,") {
            // A TUPLE constructor in PREFIX position — Haskell 2010 §3.8:
            // "Thus `(a,b,c)` and `(,,) a b c` denote the same value." The
            // parser accepts that spelling in patterns as well as expressions,
            // which is what every derived tuple body relies on.
            format!(
                "{}{}{}",
                ctor.name,
                if vars.is_empty() { "" } else { " " },
                vars.join(" ")
            )
        } else {
            format!("{} {}", ctor.name, vars.join(" "))
        }
    };

    if class == "Eq" {
        let mut arms: Vec<String> = Vec::new();
        for (ci, ctor) in ctors.iter().enumerate() {
            for (cj, other) in ctors.iter().enumerate() {
                let a = left_vars(ctor.fields.len());
                let b = right_vars(other.fields.len());
                let pat_a = ctor_pattern(ctor, &a);
                let pat_b = ctor_pattern(other, &b);
                let body = if ci == cj {
                    if a.is_empty() {
                        "True".to_string()
                    } else {
                        // Nested `if` rather than `&&`: `&&` is declared in
                        // `Prelude`, while a derived body is adopted by the
                        // CLASS's module (`RLC.Classes`), which does not see
                        // `Prelude`. A chain of conditionals needs no name.
                        let conds: Vec<String> = a
                            .iter()
                            .zip(b.iter())
                            .map(|(x, y)| format!("{x} == {y}"))
                            .collect();
                        let mut body = "True".to_string();
                        for c in conds.iter().rev() {
                            body = format!("if {c} then {body} else False");
                        }
                        body
                    }
                } else {
                    "False".to_string()
                };
                arms.push(format!("({pat_a}, {pat_b}) -> {body}"));
            }
        }
        return format!("(==) p q = case (p, q) of {{ {} }};", arms.join("; "));
    }

    // `Ord`: the same structure, but the answer is `Ordering`.
    let mut arms: Vec<String> = Vec::new();
    for (ci, ctor) in ctors.iter().enumerate() {
        for (cj, other) in ctors.iter().enumerate() {
            let a = left_vars(ctor.fields.len());
            let b = right_vars(other.fields.len());
            let pat_a = ctor_pattern(ctor, &a);
            let pat_b = ctor_pattern(other, &b);
            let body = if ci != cj {
                if ci < cj {
                    "LT".to_string()
                } else {
                    "GT".to_string()
                }
            } else if a.is_empty() {
                "EQ".to_string()
            } else {
                // Lexicographic over the fields: the first non-EQ answer wins.
                let mut chain = "EQ".to_string();
                for (x, y) in a.iter().zip(b.iter()).rev() {
                    chain = format!("case compare {x} {y} of {{ EQ -> {chain}; r -> r }}");
                }
                chain
            };
            arms.push(format!("({pat_a}, {pat_b}) -> {body}"));
        }
    }
    // The ARITY of the type, for the unary/binary pattern above.
    let _ = arity;
    format!("compare p q = case (p, q) of {{ {} }};", arms.join("; "))
}

/// The `show` body for a TUPLE of `arity` components.
///
/// GHC 9.10.3 renders `show (1,2)` as `"(1,2)"` and `show (1,2,3)` as
/// `"(1,2,3)"` — a parenthesised, comma-separated list with NO spaces
/// (measured). The body is that shape written in the language: `show` each
/// component and join with `","`, which is what makes the instance recursive
/// over the components' own `Show` instances.
/// Whether `name` is a TUPLE type constructor (`Tuple2` … `Tuple64`).
fn is_tuple_type(name: &str) -> bool {
    name.strip_prefix("Tuple")
        .is_some_and(|n| n.parse::<usize>().is_ok_and(|k| k >= 2))
}

/// Parse ONE generated method body (`show p = …;`) into `(params, body)`.
///
/// The generated text is ordinary source, so it takes the ordinary pipeline:
/// lex, parse, desugar, adopt. `owner` is the module whose text this is —
/// §5.5.2 resolves the body's free names there, which for a generated body is
/// the CLASS's module (what it names are the class's methods).
///
/// The parsed result is cached by (text, owner): a `deriving` body depends only
/// on the declaration's SHAPE and the class's module, so the same text parsed
/// during one compilation must not be lexed/parsed/desugared again for the next
/// compilation. Without the cache every compilation of a program re-parsed the
/// whole derived-instance set (63 tuple `Show` bodies included), burning both
/// time and native stack.
fn parse_generated_body(
    src: &str,
    owner: ModuleId,
    method: &str,
) -> Option<(String, (Vec<String>, crate::ast::Expr))> {
    let text = format!("instance C a where {{ {src} }}; main = ();");
    let mut methods = cached_generated_instance(text, owner)?;
    methods
        .remove(method)
        .map(|body| (method.to_string(), body))
}

/// Cache of parsed+desugared+adopted generated `instance` method bodies.
///
/// Keyed by the generated source TEXT and the module whose scope the text is
/// adopted into (`class_owner`), because both determine every node of the
/// resulting AST. The value is the instance's method map, already extracted.
fn cached_generated_instance(
    text: String,
    owner: ModuleId,
) -> Option<HashMap<String, (Vec<String>, crate::ast::Expr)>> {
    use std::sync::{Mutex, OnceLock};
    type MethodMap = HashMap<String, (Vec<String>, crate::ast::Expr)>;
    static CACHE: OnceLock<Mutex<HashMap<(String, ModuleId), MethodMap>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (text, owner);
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(&key)
    {
        return Some(hit.clone());
    }
    let parsed = parse_generated_instance_grown(&key.0, owner)?;
    cache
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .insert(key, parsed.clone());
    Some(parsed)
}

fn parse_generated_instance_uncached(
    text: &str,
    owner: ModuleId,
) -> Option<HashMap<String, (Vec<String>, crate::ast::Expr)>> {
    let toks = crate::lexer::tokenize(text).ok()?;
    let prog = crate::parser::parse(&toks, text.as_bytes()).ok()?;
    let mut parsed = prog;
    crate::desugar::desugar_program(&mut parsed, owner).ok()?;
    parsed.adopt(owner);
    let Decl::Instance { method_bodies, .. } = parsed
        .decls
        .iter()
        .find(|d| matches!(d, Decl::Instance { .. }))?
    else {
        return None;
    };
    let mut out = HashMap::new();
    for (mname, body) in method_bodies {
        let bindings = lambda_param_names(body, usize::MAX);
        out.insert(mname.clone(), (bindings, body.clone()));
    }
    Some(out)
}

/// Parse an uncached generated instance body, on a dedicated stack.
///
/// The generated bodies are ordinary source, but a wide tuple's `show` body is
/// a deeply nested `(++)` chain whose parse/lower recursion needs
/// more native stack than a default test or worker thread provides in a debug
/// build. The result does not depend on the calling thread, so running the
/// first parse on a grown stack keeps the caller's stack budget out of the
/// compiler's correctness.
fn parse_generated_instance_grown(
    text: &str,
    owner: ModuleId,
) -> Option<HashMap<String, (Vec<String>, crate::ast::Expr)>> {
    const GENERATED_PARSE_STACK: usize = 32 * 1024 * 1024;
    let text = text.to_string();
    let worker = std::thread::Builder::new()
        .stack_size(GENERATED_PARSE_STACK)
        .name("rill-generated-body".to_string())
        .spawn(move || parse_generated_instance_uncached(&text, owner))
        .ok()?;
    worker.join().ok().flatten()
}

fn tuple_show_body(arity: usize) -> String {
    let pats: Vec<String> = (0..arity).map(|i| placeholder_name(i + 1)).collect();
    let shown: Vec<String> = pats.iter().map(|p| format!("show {p}")).collect();
    // `("(" ++ ((show $t1) ++ ("," ++ (… ")"))))`
    // Each step WRAPS its argument in parentheses: `(++)` is a two-argument
    // operator, so a bare application there would apply its own result.
    let mut expr = String::from("\")\"");
    for (i, p) in shown.iter().enumerate().rev() {
        if i + 1 < shown.len() {
            expr = format!("(\",\" ++ {expr})");
        }
        expr = format!("(({p}) ++ {expr})");
    }
    expr = format!("(\"(\" ++ {expr})");
    format!("show p = case p of {{ ({}) -> {expr} }};", pats.join(", "))
}

/// Who wrote a module's declarations. The ONLY thing this decides is the
/// provenance flag [`InstanceInfo::from_prelude`] and whether a registration
/// failure is a user compile error or a compiler-bug panic — never how the
/// declarations are registered, validated or ordered.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclTrust {
    /// A user module: a registration failure is the user's error and is
    /// returned.
    User,
    /// A compiler-owned fragment (`PRELUDE`, the FFI catalog, the `Compiler`
    /// a failure is a bug in the compiler's own source and panics.
    Compiler,
}

/// Register one module's declarations.
///
/// THE single registration path. A compiler-owned fragment and a user module are
/// the same thing to Haskell 2010 §5 — a module is what it DECLARES — so they
/// take the same steps, in the same order, through this function. Anything that
/// made the Prelude register differently would be a defect, not a design.
///
/// The steps live in [`TypeEnv::register_decls_into`] (synonyms/newtypes → data
/// type names → typeclasses/instances → data type bodies); this function adds
/// the checks every module gets: its type positions must be well kinded and its
/// instance heads must agree with their classes' kinds.
///
/// `decls` come in DESUGARED: an `Equations` group is rewritten here (a
/// compiler fragment arrives that way; a user program was desugared by the
/// caller), so both forms leave as `Decl::Eval` and nothing downstream has to
/// know the intermediate one.
/// Qualify one declaration's bodies against `owner`, the same way
/// [`crate::lower::qualify_body`] does for a registered module's text.
///
/// A `Decl::Eval` has one body; a class/instance carries method bodies beside
/// its signatures. Every one of them is stamped with the module that WROTE it,
/// so an inline site elsewhere resolves its names in the right scope.
pub(crate) fn qualify_decl(decl: Decl, owner: ModuleId, env: &TypeEnv, siblings: &[Decl]) -> Decl {
    let bound: std::collections::HashSet<String> = std::collections::HashSet::new();
    let _ = siblings;
    match decl {
        Decl::Eval {
            module,
            name,
            sig,
            mut body,
            where_decls,
            bang,
            wrote_params,
            span,
        } => {
            body = crate::lower::qualify_body(&body, owner, env, &bound);
            Decl::Eval {
                module,
                name,
                sig,
                body,
                where_decls,
                bang,
                wrote_params,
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
            mut method_bodies,
            span,
        } => {
            for (_, body) in method_bodies.iter_mut() {
                *body = crate::lower::qualify_body(body, owner, env, &bound);
            }
            Decl::Instance {
                module,
                class,
                head,
                ty,
                constraints,
                head_args,
                method_equations,
                method_bodies,
                span,
            }
        }
        other => other,
    }
}

pub(crate) fn import_module(
    env: &mut TypeEnv,
    module: ModuleId,
    decls: Vec<Decl>,
    trust: DeclTrust,
) -> Result<Vec<Decl>, CompileError> {
    // An `Equations` group is DESUGARED here: inference and lowering never read
    // the intermediate form. The group is rewritten exactly as a user program's
    // is — into a `Decl::Eval` whose body is the `case`-shaped match chain — so
    // `&&`/`||` are ordinary functions with ordinary constructor patterns.
    //
    // A fragment that carries none (every user program) passes through
    // unchanged, which is why this is not a separate user/prelude branch.
    let mut desugared: Vec<Decl> = Vec::with_capacity(decls.len());
    for decl in decls {
        match decl {
            Decl::Equations { .. } => {
                let mut one = crate::ast::Module {
                    // An embedded fragment has no module header and no export
                    // list: it is desugared as a whole, never imported by name.
                    // The header of the module it lands in is not this one.
                    module: None,
                    exports: None,
                    export_members: Vec::new(),
                    imports: Vec::new(),
                    decls: vec![decl],
                    mode: crate::mode::Mode::Complete,
                    mode_explicit: false,
                };
                crate::desugar::desugar_program(&mut one, module)?;
                desugared.extend(one.decls);
            }
            other => desugared.push(other),
        }
    }
    let fail = |e: CompileError| -> CompileError {
        match trust {
            DeclTrust::User => e,
            DeclTrust::Compiler => e,
        }
    };
    // STAMP THE OWNER ON EVERY DECLARATION. A declaration carries its module
    // (`Decl::module`), and that field is the ANSWER to "which module wrote
    // this?" — the question lowering asks when it must resolve a name inside a
    // body that belongs to somebody else. Leaving it at the placeholder made
    // `decl.module()` answer id 0 (`<unknown>`) for EVERY compiler-module
    // declaration, so the only remaining way to guess an owner was the SPAN —
    // and a `Decl::Builtin` is assembled in Rust and has no span at all
    // (MEASURED: `(0, 0)`).
    // QUALIFY every body's free names with THIS module, before the names are
    // registered: a body belongs to the module that WROTE it, so its references
    // denote that module's entities and never a caller's (§5.5.2 — an inlining
    // site is not a scope).
    //
    // MEASURED, and the reason this is here: `Data.Array`'s `bounds a =
    // arrayBounds a` names `arrayBounds`, which `Compiler` declares and
    // `Data.Array` imports. Without the qualifier the body was lowered from
    // whichever module was current and reported "unknown `arrayBounds` in value
    // lowering" — the SAME defect the instance-body fix addressed, one path
    // over. An ordinary definition needs it for the same reason a method body
    // does.
    //
    // Registration is the ONE place the owner is known for every path, so the
    // qualifier is attached here rather than at each inline site.
    //
    // ADOPT FIRST. `decls` are this module's text (§5.1), and the desugaring
    // performed above may have CREATED references (`>>=` out of a `do`, a match
    // out of a guard). Adoption states the fact for the whole tree — including
    // the bound λ-parameters, whose owner is provenance rather than a hint — and
    // `qualify_decl` then resolves each top-level name against this module's
    // imports. A declaration that arrives already resolved (its owner is another
    // module) is left alone by the qualifier, which is what makes an inlined
    // fragment keep its own scope.
    for d in desugared.iter_mut() {
        d.adopt(module);
    }
    for d in desugared.iter_mut() {
        *d = crate::lower::qualify_decl(d, module, env);
    }
    env.register_decls_into(module, &desugared).map_err(fail)?;
    // Every type position must be well kinded, and every instance head must
    // agree with its class's kind. A compiler-owned fragment never passes the
    // program-level walk, so without this its kind contract would go unchecked;
    // a user module is checked here for the same reason and by the same code.
    env.validate_type_names(&desugared, module).map_err(fail)?;
    for decl in &desugared {
        if let Decl::Instance {
            class, head, span, ..
        } = decl
        {
            env.check_instance_head(class, head, module, *span)?;
        }
    }
    // Provenance, not behaviour: an instance body from a compiler fragment is
    // trusted machinery and is not re-validated against the USER's (possibly
    // shadowing) data declarations. The flag is per DECLARATION, and it is
    // recorded on the OWNER's table — the only store.
    if trust == DeclTrust::Compiler {
        for decl in &desugared {
            if let Decl::Instance { class, ty, .. } = decl {
                if let Some(info) = env
                    .symbols
                    .get_mut(&module)
                    .and_then(|syms| syms.instances.get_mut(class.as_str()))
                    .and_then(|by_ty| by_ty.get_mut(ty.as_str()))
                {
                    info.from_prelude = true;
                }
            }
        }
    }
    Ok(desugared)
}

/// Parse an EMBEDDED module's text and register it.
///
/// The text is the compiler's own (a `const &str`), so a lex/parse failure is a
/// compiler bug and panics; registration failures are reported the same way.
/// Register one compiler-owned module's text into `module`.
///
/// THE HEADER DECIDES THE SURFACE. `module M (…) where` states what the module
/// exports (§5.2), so there is no second place to say it: the `only` field that
/// used to override the header from the Import entry is gone.
#[doc(hidden)]
pub fn foldable_source_for_test() -> &'static str {
    PRELUDE_BOOL
}

/// The module NAMES a compiler-owned module's text imports, in order (§5.3).
///
/// Lexing is enough: an `import` line is `import [qualified] modid …`, so the
/// name follows the keyword and a `.`-separated `conid` continues it. The
/// authoritative parse happens in `import_embedded_module`; this only answers
/// "what must be compiled BEFORE me", which the recursion needs first.
fn parse_import_names(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("import ") else {
            continue;
        };
        let rest = rest.trim_start();
        let rest = rest.strip_prefix("qualified ").unwrap_or(rest).trim_start();
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_')
            .collect();
        if !name.is_empty() {
            out.push(name);
        }
    }
    out
}

/// Tarjan SCCs over a dependency graph; returns components in
/// dependency-first order (a component follows every component it depends on).
fn scc_dependency_order(
    names: &[String],
    graph: &HashMap<String, Vec<String>>,
) -> Vec<Vec<String>> {
    struct State {
        index: usize,
        stack: Vec<String>,
        on_stack: HashSet<String>,
        indices: HashMap<String, usize>,
        low: HashMap<String, usize>,
        out: Vec<Vec<String>>,
    }
    fn strongconnect(
        v: &str,
        graph: &HashMap<String, Vec<String>>,
        names: &[String],
        st: &mut State,
    ) {
        st.indices.insert(v.to_string(), st.index);
        st.low.insert(v.to_string(), st.index);
        st.index += 1;
        st.stack.push(v.to_string());
        st.on_stack.insert(v.to_string());
        if let Some(deps) = graph.get(v) {
            for w in deps {
                if !st.indices.contains_key(w) {
                    strongconnect(w, graph, names, st);
                    let lw = st.low[w];
                    let lv = st.low[v];
                    st.low.insert(v.to_string(), lv.min(lw));
                } else if st.on_stack.contains(w) {
                    let iw = st.indices[w];
                    let lv = st.low[v];
                    st.low.insert(v.to_string(), lv.min(iw));
                }
            }
        }
        let lv = st.low[v];
        let iv = st.indices[v];
        if lv == iv {
            let mut component = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack.remove(&w);
                if names.iter().any(|n| n == &w) {
                    component.push(w.clone());
                }
                if w == v {
                    break;
                }
            }
            component.sort();
            if !component.is_empty() {
                st.out.push(component);
            }
        }
    }
    let mut st = State {
        index: 0,
        stack: Vec::new(),
        on_stack: HashSet::new(),
        indices: HashMap::new(),
        low: HashMap::new(),
        out: Vec::new(),
    };
    for n in names {
        if !st.indices.contains_key(n) {
            strongconnect(n, graph, names, &mut st);
        }
    }
    st.out
}

/// Parse the `import` declarations of an embedded module for their names and
/// specs (§5.3), preserving source order.
fn parse_embedded_imports(src: &str) -> Vec<(String, Option<crate::ast::ImportSpec>)> {
    let Ok(toks) = crate::lexer::tokenize(src) else {
        return Vec::new();
    };
    let Ok(parsed) = crate::parser::parse(&toks, src.as_bytes()) else {
        return Vec::new();
    };
    parsed
        .imports
        .into_iter()
        .map(|i| (i.module, i.spec))
        .collect()
}

fn import_embedded_module(
    env: &mut TypeEnv,
    module: ModuleId,
    name: &str,
    src: &str,
) -> Vec<crate::ast::Decl> {
    let toks = crate::lexer::tokenize(src);
    let toks = match toks {
        Ok(t) => t,
        Err(e) => panic!(
            "module text must LEX, and `{}` does not: {e}",
            src.lines().take(3).collect::<Vec<_>>().join(" / ")
        ),
    };
    let program = crate::parser::parse(&toks, src.as_bytes());
    // NOT a `debug_assert`: release builds skipped it, so a prelude that stopped
    // parsing surfaced as `Option::unwrap() on None` — a message naming neither
    // the prelude nor the error. The prelude is the program's foundation; a
    // broken one must say so in every profile.
    if let Err(e) = &program {
        panic!("prelude must parse: {e}");
    }
    // BOUND THE IMPORT BY ITS EXPORT LIST. A module without a list imports
    // everything; a module with one introduces ONLY those names, so a private
    // helper (or `lazy-prelude`'s terminator) can never be reached by an
    // importer that did not ask for it.
    // DESUGAR FIRST, exactly as the program path does (`lib.rs`). A compiler-
    // owned module is a module: its `instance` bodies need the SAME clause merge
    // a user module's do, and registering the raw AST left every instance's
    // `method_bodies` EMPTY — measured, `instance Monad (ST s)` registered with
    // no methods at all and `>>=` reported "no instance of `Monad` for
    // constructor `ST`".
    let mut parsed = program.ok().unwrap();
    if let Err(e) = crate::desugar::desugar_program(&mut parsed, module) {
        panic!("the compiler-owned module `{}` must desugar: {e}", module);
    }
    // ALL declarations are REGISTERED; what the module EXPORTS is a separate
    // question, answered by its header (§5.2). Filtering registration by an
    // export list would make a private helper unnameable inside its own module.
    let decls: Vec<crate::ast::Decl> = parsed.decls;
    let imported = match import_module(env, module, decls, DeclTrust::Compiler) {
        Ok(d) => d,
        Err(e) => {
            panic!("compiler-owned prelude/catalog is ill-formed: {e}")
        }
    };
    // THE MODULE'S EXPORT LIST (Haskell 2010 §5.2).
    //
    // A compiler-owned module has no header text, so its surface is stated here:
    //   * a written `import.only` restriction, when the `Import` entry has one
    //     (`lazy-prelude` exports exactly `from`);
    //   * otherwise §9.1's own answer — everything the module DECLARES, plus the
    //     entities §9's Prelude export list NAMES even though they are declared
    //     elsewhere. `Int`, `Integer`, `Char`, `Double`, `IO` are `Compiler`'s
    //     and appear in §9's list, which is how a program sees them.
    //
    // The second half is not a convenience: §5.2 allows an export list entry to
    // be "an entity that it imports from some other module", and §9 does exactly
    // that for the built-in types. Without it a program would lose `Int` the
    // moment `Compiler` stopped being transitively visible.
    // THE MODULE'S OWN HEADER WINS (§5.2).
    //
    // A compiler-owned module is a MODULE: if its text carries
    // `module M (…) where`, that list IS the surface, and the `Import` entry's
    // `only` is only the fallback for a module whose text has no header. Before
    // this, the header was parsed and then DISCARDED — MEASURED: writing
    // `module Data.Array (module Data.Ix, …) where` left `Data.Array`'s export
    // list as the auto-derived one, so the re-export never happened.
    let header_exports: Option<Vec<String>> = parsed
        .exports
        .as_ref()
        .map(|list| list.iter().map(|n| n.clone()).collect());
    let exports = match header_exports {
        Some(only) => Some(only),
        None => {
            // Every name the module DECLARES — from its SYMBOL table, not from
            // `Decl::name()`: a `Decl::Class` is named by its CLASS, and its
            // METHODS (`show`, `fmap`, …) are values a user program calls, so
            // reading declarations alone dropped them and `show` became
            // `unknown identifier`.
            //
            // WHAT IS DECLARED HERE, AND NOTHING ELSE (§5.2):
            //
            //   > If the export list is omitted, all values, types and classes
            //   > **defined in the module** are exported, but **not those that
            //   > are imported**.
            //
            // This is the whole reason the surface needs no hand-written list.
            // MEASURED BEFORE: the list here was `declared ∪ every imported
            // name`, so `RLC.Classes` exported 244 names of which **170 belonged
            // to other modules**, `Prelude` 241 of which were imported, and
            // `Data.Ix` 13 of its 18 were `RLC.base`'s primitives. A module's imports are
            // names it USES, not names it supplies; handing them on made
            // `module X` a re-export edge, so a single `module RLC.base` entry
            // would have published `__add_int` and the rest of the
            // representation. The leak was in this line, not in the choice of
            // export form.
            //
            // A name the module wants to hand on is now written in its HEADER
            // (§5.2 form 2/3), which is where a reader looks for it.
            let mut listed: Vec<String> = env
                .symbols
                .get(&module)
                .map(|syms| syms.declared.keys().map(|(n, _)| n.clone()).collect())
                .unwrap_or_else(|| imported.iter().map(|d| d.name().to_string()).collect());
            listed.sort();
            listed.dedup();
            Some(listed)
        }
    };
    // §9.1's OWN LIST names the built-in vocabulary the Prelude does not
    // declare — see [`PRELUDE_LANGUAGE_EXPORTS`]. It applies to the FINAL
    // surface, because §5.2 lets a written entry name an entity the module
    // IMPORTS: whether the Prelude wrote its list or omitted it, the surface
    // §9.1 states is the same one.
    let exports = match exports {
        Some(mut list) if Some(module) == env.module_named("Prelude") => {
            for n in PRELUDE_LANGUAGE_EXPORTS
                .iter()
                .map(|n| (*n).to_string())
                .chain(prelude_tuple_exports())
            {
                if !list.contains(&n) {
                    list.push(n);
                }
            }
            list.sort();
            list.dedup();
            Some(list)
        }
        other => other,
    };
    env.set_module_exports(module, exports);
    // §5.2 form 2 rides beside the flat list: the header's `T(..)`/`T(m1, …)`
    // entries say what travels WITH a name, and `exports_name` reads them back.
    env.set_module_export_members(module, parsed.export_members.clone());
    imported
}

/// The names §9.1's Prelude export list takes from the built-in layer.
///
/// Haskell 2010 §9: `module Prelude (… Bool(False, True), Maybe(Nothing, Just),
/// Either(Left, Right), Ordering(LT, EQ, GT), Char, String, Int, Integer, Float,
/// Double, Rational, IO, …)`. Their REPRESENTATIONS are declared by `Compiler`
/// (`data Int = I# Int#`), and §5.2 lets an export list name an imported entity,
/// so they are re-exported here by name.

/// What a method call's class variable resolves to, or why it does not.
///
/// The three outcomes are the WHOLE judgement of instance selection: exactly one
/// instance satisfies the known types, nothing is known yet, or the request is
/// ambiguous. A caller maps `Deferred` to a residual (never to an error) — the
/// position may still be settled by the enclosing expression.
#[derive(Debug, Clone)]
pub enum Selected {
    /// Exactly one instance matches; `key` is its registry key.
    One {
        /// The instance's registry key (`Double`, `Ratio`, `Tuple2 Int Int`).
        key: String,
        /// The class variable's solved value, for the method's instantiation.
        subst: crate::types::infer::ClassVarSubst,
    },
    /// Nothing is known yet — the caller must emit a residual.
    Deferred,
    /// Two or more instances match; `keys` names them for the diagnostic.
    Ambiguous {
        /// Every matching registry key, in registry order.
        keys: Vec<String>,
    },
}

/// The builtin type constructors the compiler supplies, with their arity.
///
/// Moved here from a field: they are FIXED (`Set a`, `Map k v`, `Tuple2 a b` are
/// the language's own vocabulary), so a `const` states them once. Every entry
/// becomes a `Compiler` declaration during seeding, which is what gives it an
/// owner and a path.
///
/// `STArray` is deliberately ABSENT: the PRELUDE declares it, and listing a
/// prelude-declared name here gave it two owners — measured, §5.5.2 reports
/// that as `Ambiguous occurrence` at the use. `FixedBuffer` and `Tape` ARE
/// compiler-supplied buffer constructors (the second is backed at runtime by
/// rill-core's heap-allocated `TapeLoop`), so `RLC.base` declares them here.
/// The HIGHEST tuple arity the language provides.
///
/// Haskell 2010 §6.1.6 requires "at least 15"; GHC 9.10.3 provides exactly 64
/// and answers `A 200-tuple is too large for GHC (max size is 64)` above that
/// (measured). rill follows the reference implementation's ceiling, which
/// satisfies the Report's floor, and every arity is a separate type
/// constructor.
pub const TUPLE_MAX_ARITY: usize = 64;

/// The TYPE CONSTRUCTOR's name for the built-in list.
///
/// Haskell 2010 §4.1.3: `data [a] = [] | a : [a]` — the type's own name is `[]`,
/// the same spelling as its nullary constructor but in the TYPE namespace. GHC
/// 9.10.3 measures `f :: [Int] -> Int`, `f :: [] Int -> Int` and `type L = []`
/// as all legal, and answers `Not in scope: type constructor or class 'List'`.
pub const LIST_TY: &str = "[]";

/// The NAME of an `n`-ary tuple: `Tuple2`, `Tuple3`, … — the spelling
/// `GHC.Tuple` DECLARES, and the one the parser maps `(a, b)` and `(,,)` onto.
///
/// MEASURED on GHC 9.10.3: `GHC.Tuple` declares a REAL data type for every
/// arity 2…64 — `:i GHC.Tuple.Tuple2` answers
/// `data Tuple2 a b = (,) a b`, not a synonym — but EXPORTS them under the
/// constructor spelling: the interface's `exports:` list holds `(,){(,)}`,
/// `(,,){(,,)}`, … and no `Tuple2` line. Two spellings, ONE entity, which is why
/// `ghc -e ':i (,)'` and `:i GHC.Tuple.Tuple2` print the same declaration.
///
/// What a program can NAME is the exported spelling only: `ghc -e ':i Tuple2'`
/// answers ``Not in scope: type constructor or class 'Tuple2'``, and the Prelude
/// re-exports no `TupleN` at all. So `data Tuple2 = MyPair Double` is harmless in
/// GHC — see [`tuple_ctor_name`] for the rill side of this.
pub fn tuple_name(arity: usize) -> String {
    format!("Tuple{arity}")
}

/// The tuple CONSTRUCTOR's spelling for a given arity — `(,)` for 2, `(,,)` for
/// 3, and so on.
///
/// Haskell 2010 §3.8: "The constructor for an n-tuple is denoted by `(,…,)`,
/// where there are n − 1 commas. Thus `(a,b,c)` and `(,,) a b c` denote the same
/// value." The TYPE is a separate entity with its own spelling, and rill names
/// it `Tuple2`, `Tuple3`, … — so a tuple has TWO names, exactly as `Maybe` has
/// the type `Maybe` and the constructor `Just`.
///
/// That separation is not cosmetic. A single name for both made
/// `constructor_owner_of` answer `None` for a tuple: the constructor table
/// cannot hold an entry under the type's own spelling without shadowing the
/// type, so registration was skipped (`compiler.rs`, `if c.name == *name
/// { continue; }`). The consequence was that `Tuple2 0 2` had no constructor
/// identity, and every position that asks "what does an application of this
/// construct?" — most visibly `Ix` dispatch — saw a bare type name.
pub fn tuple_ctor_name(arity: usize) -> String {
    // Arity 0 is `()`, arity 1 is grouping (Haskell 2010 §3.9: `(e)` is `e`),
    // so only 2 and above are tuples at all (§3.8: k ≥ 2).
    let commas = arity.saturating_sub(1);
    format!("({})", ",".repeat(commas))
}

/// Whether `name` is a TUPLE type constructor's spelling (`Tuple2`, `Tuple3`).
///
/// The parser needs this to tell the bare-constructor form `(,) Int` (a type
/// constructor applied AFTER its parentheses) from an ordinary tuple TYPE
/// `(a, b)`, which absorbs its components inside them.
pub fn is_tuple_name(name: &str) -> bool {
    name.strip_prefix("Tuple")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub const BUILTIN_CTOR_KINDS: &[(&str, usize)] = &[
    // `Int` and `Double` are `data` (declared in `Compiler::shapes` with their
    // `I#`/`D#` constructors). They are listed here because this table is what
    // the KIND registry is built from, and a `data` type with no kind entry is
    // `unknown type name` at its first use — measured: the Prelude failed to
    // load with exactly that message once the scalar leaves were removed.
    ("Int", 0),
    // `data Char = C# Char#` is a SHAPE in [`Compiler::shapes`]; the kind
    // registry needs the name too, or `f :: Char -> Int` reports
    // `unknown type name 'Char'` (measured before this entry existed).
    ("Char", 0),
    ("Double", 0),
    // `Integer` is `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`,
    // declared as a SHAPE in [`Compiler::shapes`] because its payloads are the
    // unlifted primitives. The kind registry is separate and needs the name:
    // without it the Prelude fails to load with `unknown type name 'Integer'`.
    ("Integer", 0),
    // `data () = ()` is a SHAPE in [`Compiler::shapes`], and `()` is the type's
    // NAME (Haskell 2010 §4.1.2 `gtycon → ()`). The kind registry needs it too,
    // or a signature spelling `ST s ()` reports `unknown type name '()'`.
    ("()", 0),
    (LIST_TY, 1), // `[] a` — the list type constructor
    // `Maybe`/`Either` are NOT here either: §6.1.8 declares them in the
    // Prelude's own TEXT, and a declaration brings its own kind (§4.1.2). An
    // entry here would be a SECOND registration of the same name — measured,
    // `Ambiguous occurrence `Maybe`` at load.
    //
    // `Map`/`Set` are NOT here: Haskell 2010 §6.3 gives no `Map` or `Set`, and
    // they were rill extensions whose operations carried the arity in their
    // SEMANTICS (`insert` meant "map insert" at 3 arguments and "set insert" at
    // 2). They return as ordinary modules declared in the language, with their
    // operations as CLASS METHODS, so that one name means one thing.
    // NO `Tuple2` ENTRY. The tuple family is DECLARED, one `Decl::Data` per
    // arity, beside the other language types — a table entry here would be a
    // SECOND registration of one name (§4.1.2: a declaration brings its own
    // kind) and measured as `Multiple declarations of Tuple2`.
    ("Array", 2),       // i e
    ("FixedBuffer", 1), // elem
    // `Tape elem` is the second BUFFER type — an ordinary constructor
    // application whose physical storage is rill-core's heap-backed
    // `TapeLoop` rather than a signal region page. Like `FixedBuffer` it is a
    // `Buffer` and NOT a `Num`.
    ("Tape", 1),
];

/// The tuple type constructors ABOVE arity 2: `Tuple3`, … `Tuple15`.
///
/// Kept out of [`BUILTIN_CTOR_KINDS`] because that table is a fixed array and
/// the arity family is generated, but they are the same KIND of name: each
/// arity is an independent type constructor (Haskell 2010 §6.1.6), not a
/// synonym for a nested pair.
pub fn tuple_ctor_kinds() -> impl Iterator<Item = (String, usize)> {
    (3..=TUPLE_MAX_ARITY).map(|arity| (tuple_name(arity), arity))
}

impl TypeEnv {
    fn stamp_shape_owner_impl(v: &mut ValueTy, owner: ModuleId) {
        fn go(v: &mut ValueTy, owner: ModuleId) {
            match v {
                ValueTy::Con(_, o, args) => {
                    if *o == ModuleId::default() {
                        *o = owner;
                    }
                    for a in args.iter_mut() {
                        go(a, owner);
                    }
                }
                ValueTy::Thunk(a, r) => {
                    go(a, owner);
                    go(r, owner);
                }
                ValueTy::TyConApp(_, args) => {
                    for a in args.iter_mut() {
                        go(a, owner);
                    }
                }
                _ => {}
            }
        }
        go(v, owner);
    }

    /// The symbol for `name` in THIS environment's table.
    ///
    /// The ONE way a `Symbol` is produced while a program is compiled: every
    /// type name a `ValueTy` carries comes from here, so the table that
    /// resolves it is the same one that made it.
    pub fn intern(&self, name: &str) -> crate::types::symbol::Symbol {
        self.names.intern(name)
    }

    /// The module that DECLARES the type constructor `name` visible from
    /// `from`, or `0` when no type declaration resolves there.
    ///
    /// A `ValueTy::Con` carries its declaring module, so every conversion of a
    /// type name to a value type asks THIS question in the scope the name was
    /// written in (§5.5.2).
    pub fn tycon_owner_in(&self, name: &str, from: ModuleId) -> ModuleId {
        match self.resolve(name, NameSpace::TyCon, from) {
            Resolution::Declared(b) => b.module,
            // A name that does not resolve in `from`'s scope (or resolves
            // ambiguously) can still arrive from generated/inlined compiler
            // text — e.g. `ST` from `RLC.Internal.ST`'s instance inlined into
            // a module that never imports that module. Such a name denotes the
            // compiler's own declaration; a user declaration that is actually
            // in scope would have resolved as `Declared` above.
            _ => self.builtin_owner(name),
        }
    }

    /// The module that declares the language's BUILTIN type `name` — the
    /// declaration the compiler itself means when it names `Double`, `Int`,
    /// `Bool`, `[]`, `Tuple2`, `IO`, ….
    ///
    /// Modules are allocated in seeding order, so the lowest module id that
    /// declares the type is the compiler's built-in layer; a user module's
    /// same-spelled declaration has a higher id and is a DIFFERENT entity.
    /// `0` when no module declares the name.
    pub fn builtin_owner(&self, name: &str) -> ModuleId {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(syms) = self.symbols.get(&id) {
                if syms
                    .declared
                    .get(&(name.to_string(), NameSpace::TyCon))
                    .is_some()
                {
                    return id;
                }
            }
        }
        ModuleId::default()
    }

    /// The spelling of `sym`, resolved through this environment's table.
    pub fn name_of(&self, sym: crate::types::symbol::Symbol) -> String {
        self.names.name_of(sym)
    }

    /// The registry-key spelling of a constructor `(symbol, owner)`.
    ///
    /// The key has always been the nominal spelling for a built-in (or
    /// single-declaration) type. Two entities with one spelling need distinct
    /// keys, so a non-builtin owner that shares its spelling with another
    /// declaring module gets the module-qualified spelling `<module>.<name>`.
    /// That keeps every existing built-in key (`Double`, `Tuple2 Int Int`,
    /// `[]`, `FixedBuffer`) unchanged while a user `data Tuple2` no longer
    /// collides with `RLC.base`'s tuple.
    pub fn key_spelling(&self, sym: Symbol, owner: ModuleId) -> String {
        let name = self.name_of(sym);
        let mut owners_here: Vec<ModuleId> = self
            .symbols
            .iter()
            .filter(|(_, syms)| {
                syms.declared
                    .contains_key(&(name.clone(), NameSpace::TyCon))
            })
            .map(|(id, _)| *id)
            .collect();
        if owners_here.len() > 1
            && owner != ModuleId::default()
            && owner != self.builtin_owner(&name)
        {
            owners_here.sort_unstable();
            return format!("{}.{}", self.module_name(owner), name);
        }
        name
    }

    /// Whether `v` is the declared `Integer` sum with no arguments.
    ///
    /// `Integer` is a DECLARED sum type, so every site that used to ask "is this
    /// the Integer leaf" asks this instead. ONE helper, so a later change to the
    /// declaration cannot miss a site.
    pub fn is_integer_ty(&self, v: &ValueTy) -> bool {
        matches!(v, ValueTy::Con(n, owner, args)
            if n.is(self, "Integer") && *owner == self.builtin_owner("Integer") && args.is_empty())
    }

    /// Whether `v` is the LIFTED `Int` — `data Int = I# Int#`.
    ///
    /// Two spellings mean this ONE type: the leaf variant the compiler carries
    /// internally (`ValueTy::Int`) and the registry spelling a signature
    /// produces (`Con("Int", [])`). They are the same lifted type, and `Int#`
    /// (`Prim("Int#")`) is a DIFFERENT one — it is the unboxed payload.
    ///
    /// Rewriting the three conditions that name `Int` is not enough: a literal's
    /// target, a kernel's expected argument and a generic position each arrive
    /// in one spelling or the other depending on whether a signature was
    /// written, so the question has to be asked by NAME.
    pub fn is_int_ty(&self, v: &ValueTy) -> bool {
        // ONE spelling now, so this is a name test and nothing else: the arms
        // that also accepted a leaf existed only while `Int` had two
        // representations. `Int#` is `Prim("Int#")` and is a DIFFERENT type —
        // unlifted — which this correctly answers `false` for.
        matches!(v, ValueTy::Con(n, owner, args)
            if args.is_empty() && n.is(self, "Int") && *owner == self.builtin_owner("Int"))
    }

    /// Whether `v` is the LIFTED `Double` — `data Double = D# Double#`. The
    /// same two-spelling question as [`Self::is_int_ty`].
    pub fn is_double_ty(&self, v: &ValueTy) -> bool {
        matches!(v, ValueTy::Con(n, owner, args)
            if args.is_empty() && n.is(self, "Double") && *owner == self.builtin_owner("Double"))
    }

    /// `(a -> List b) -> List a -> List b`: the result element type for
    /// `concatMap`, read off the closure's RETURN list element.
    pub(crate) fn concat_map_result_elem(
        &self,
        closure_ty: &ValueTy,
        source_elem: ValueTy,
    ) -> ValueTy {
        match closure_ty {
            ValueTy::Thunk(_, ret) => match ret.as_ref() {
                ValueTy::Con(name, owner, inner)
                    if name.is(self, crate::types::ty::LIST_TY)
                        && *owner == self.builtin_owner(crate::types::ty::LIST_TY) =>
                {
                    inner.first().cloned().unwrap_or(source_elem)
                }
                _ => source_elem,
            },
            _ => source_elem,
        }
    }

    /// The type arguments of a `List` value type (`[elem]`), if `t` is one.
    pub fn list_type_args<'a>(&self, t: &'a ValueTy) -> Option<&'a Vec<ValueTy>> {
        match t {
            ValueTy::Con(name, owner, inner)
                if name.is(self, crate::types::ty::LIST_TY)
                    && *owner == self.builtin_owner(crate::types::ty::LIST_TY) =>
            {
                Some(inner)
            }
            _ => None,
        }
    }

    /// The type arguments of an `Array i e` value type (`[index, elem]`), if `t`
    /// is one.
    pub fn array_type_args<'a>(&self, t: &'a ValueTy) -> Option<&'a Vec<ValueTy>> {
        match t {
            ValueTy::Con(name, owner, inner)
                if name.is(self, "Array") && *owner == self.builtin_owner("Array") =>
            {
                Some(inner)
            }
            _ => None,
        }
    }

    /// The index type `i` of an `Array i e` value type, or the builtin constant
    /// `Int` when the argument is not an array.
    ///
    /// An unresolved index type is not a `Double`: arrays store their bounds
    /// verbatim as a `Tuple2 i i`
    /// whose fields the buffer bridge always builds as `Int`, so a `Double`
    /// fallback would mistype the stored value the caller is about to read.
    pub fn array_index_ty(&self, t: Option<&ValueTy>) -> ValueTy {
        t.and_then(|t| self.array_type_args(t))
            .and_then(|inner| inner.first().cloned())
            .unwrap_or_else(|| ValueTy::int_ty(self))
    }

    /// The element type `e` of an `Array i e` value type; `Double` when unknown.
    pub fn array_elem_ty(&self, t: Option<&ValueTy>) -> ValueTy {
        t.and_then(|t| self.array_type_args(t))
            .and_then(|inner| inner.get(1).cloned())
            .unwrap_or_else(|| ValueTy::double_ty(self))
    }

    /// The index type `i` of a `Tuple2 i i` value type (`arrayFromList`'s bounds), or
    /// the builtin constant `Int` when the argument is not a pair.
    ///
    /// As with [`array_index_ty`], the fallback is the builtin `Int`, not a
    /// numeric `Double` fallback: the stored bounds are `Int` pairs on
    /// every path that the interpreter builds (`arrayFromBuffer`), so typing an
    /// unresolved parameter as `Double` would drift from the runtime value.
    pub fn pair_index_ty(&self, t: Option<&ValueTy>) -> ValueTy {
        // `Tuple2` reaches this helper in BOTH flavours: a record literal lowers to
        // `Data("Tuple2", …)` while an inferred/parameter type is `App("Tuple2", …)`.
        // Matching only `App` silently degraded a 2-D bound (`Tuple2 (Tuple2 Int Int)
        // (Tuple2 Int Int)`) to a flat `Int` index.
        match t {
            Some(ValueTy::Con(name, owner, inner))
                if name.is(self, crate::types::ty::tuple_name(2).as_str())
                    && *owner == self.builtin_owner(&crate::types::ty::tuple_name(2)) =>
            {
                inner
                    .first()
                    .cloned()
                    .unwrap_or_else(|| ValueTy::int_ty(self))
            }
            _ => ValueTy::int_ty(self),
        }
    }

    /// The `Tuple2 i e` association-list element's SECOND type argument (the
    /// element type `e` of an index-typed `List (Tuple2 i e)`).
    ///
    /// `None` when the argument is not a known `Tuple2` (a still-unresolved
    /// element type must stay UNKNOWN, not be pinned to a numeric default).
    pub fn pair_second_ty(&self, t: Option<&ValueTy>) -> Option<ValueTy> {
        match t {
            Some(ValueTy::Con(name, owner, inner))
                if name.is(self, crate::types::ty::tuple_name(2).as_str())
                    && *owner == self.builtin_owner(&crate::types::ty::tuple_name(2)) =>
            {
                inner.get(1).cloned()
            }
            _ => None,
        }
    }

    /// A `TypeEnv` with the predefined scalar registry, the builtin
    /// constructor table, the builtin `Maybe`/`Tuple2`/`Either` type shapes, and
    /// the category-theory prelude (`Functor`/`Applicative`/`Monad`/`Monoid`
    /// classes + instances) registered.
    ///
    /// The scalars are seeded ONCE here; a program's own declarations extend
    /// this same environment ([`crate::types::infer::infer_module`]), so
    /// there is no second name table anywhere.
    /// [`Self::with_builtins`] for an explicit evaluation mode.
    ///
    /// `Mode::Complete` additionally registers [`LAZY_PRELUDE`], whose recursive
    /// `from` is meaningless (and forbidden) under Strict.
    pub fn with_builtins_mode(mode: Mode) -> Self {
        let mut ctor_kinds: Vec<(String, usize)> = BUILTIN_CTOR_KINDS
            .iter()
            .map(|(n, a)| ((*n).to_string(), *a))
            .collect();
        // THE TUPLE FAMILY IS NOT SEEDED HERE. Each arity is DECLARED, one
        // `Decl::Data` with its `deriving` clause, beside the other language
        // types (§6.1.6, §4.3.3) — a seed would be a SECOND registration of one
        // name, measured as `Multiple declarations of Tuple3`.
        // The buffer type CONSTRUCTORS: a name whose values carry the
        // `Buffer`/`Num` instance tower. Both are ordinary constructor
        // applications now (`FixedBuffer elem`, `Tape elem`), so the registry
        // answers "is this a buffer type?" for the FFI classifier and the
        // instance-key test alike.
        let buffer_ctors =
            std::collections::HashSet::from(["FixedBuffer".to_string(), "Tape".to_string()]);
        // NOTE: the `Var(1)`/`Var(2)` ids below are NOT unification variables —
        // they are placeholder parameter positions inside the builtin type
        // shapes (`Maybe a`, `Tuple2 a b`, `Either a b`). They collide with the
        // live inference var space (`Ctx::next` counts from 0), so any Phase
        // 7/8 consumer that resolves these shapes MUST instantiate them with
        // fresh ids before unifying against a live `Subst`.
        // The name table this environment will own. The `data` shapes below
        // are built BEFORE the `TypeEnv` literal exists, so the symbols they
        // carry are interned here and the finished table is moved into the
        // environment afterwards — one table, one owner, no global lookup.
        let mut names = crate::types::symbol::Interner::new();
        let list_sym = names.intern(crate::types::ty::LIST_TY);
        // Classes are declared in the PRELUDE text ONLY: one source of truth.
        // (`Eq`/`Ord` used to be built here as well, with wrong unary `eq`/`lt`
        // methods, which made operators impossible to express as methods.)
        let mut env = TypeEnv {
            buffer_ctors,
            names,
            builtin_modules: crate::types::registry::builtin_modules(mode),
            ..TypeEnv::default()
        };
        // The predefined scalar/primitive types: Haskell 2010 §6.4.1 spells the
        // numeric leaves `Int`/`Double`, `Bool` and `String` are the Prelude's,
        // `Buffer` is rill's buffer value, and `()` is the unit type (Haskell
        // 2010 spells the unit type as the empty tuple; there is no `Void`
        // type name). This is the ONE place that says which names are types —
        // every consumer asks [`TypeEnv::type_entry`].
        // `Bool` is NOT here: it is a declared data type
        // (`data Bool = False | True` in the PRELUDE), registered by the
        // prelude's own `Decl::Sum` path like every other sum. Nothing in this
        // registry knows a boolean.
        // The scalar types (`Int`, `Double`, `String`, `()`, `Buffer`, and the
        // unboxed `Int#`/`Double#`/`ByteArray#`) are the `Compiler` module's
        // declarations, registered with its other names below. Their levity,
        // FFI role and buffer-element role are the TYPE's own properties, so
        // they travel with the declaration.
        // The single language prelude: classes, instances, the primitive
        // tokens, and the buffer type — declared in rill-lang itself so they are
        // first-class entities. A parse failure here is a compiler bug (the
        // constant is fixed) — assert loudly.
        // The compiler's primitive module FIRST: the Prelude's own declarations
        // may name what it introduces. Tokenized with hash names allowed — see
        // `Compiler` module — because those names are the compiler's, not the
        // language's.
        // The IMPLICIT IMPORT: each module this program's mode accepts, in
        // order. There is no separate "Prelude" path — a module is a module.
        // RECURSION, not a loop: compiling a module compiles its imports
        // first. A flat loop writes every module into one environment and has no
        // stack frame that says "I am compiling M", so the only way to name the
        // module is ambient state — measured, that is what broke the earlier
        // attempt (550/1106 and 512/1144).
        // NO superclass derivation. Measured on GHC 9.10.3: `instance Monad Box`
        // with no `Applicative Box` is `No instance for 'Applicative Box'
        // arising from the superclasses of an instance declaration` — the
        // superclass is REQUIRED, never synthesised. A synthesised instance is
        // a second source of truth for one pair, and its template body resolved
        // methods (`(>>=)`) at a class variable that no instance had selected.
        // The superclass requirement is checked AFTER the modules are compiled:
        // it reads `typeclasses`/`instances`, which the prelude fills, so an
        // early call would examine nothing. Measured: it silently passed.

        // Builtin polymorphic functions: `runST : (forall s. ST s a) -> a` is a
        // forall-typed ordinary function (NOT a foreign decl — FFI conversion
        // hits its `other` arm on `forall`, and it is not instance-dispatched).
        // The `ST s a` type is declared in `PRELUDE`; rank-N application
        // of the signature lives in `infer_apply_impl`.

        // The `builtin_sigs` catalog is assembled in Rust, so it never passes
        // the program-level kind walk — hold it to the SAME contract here. A
        // `* -> *` constructor in a `*` position in a builtin signature is a
        // compiler bug, not something a converter downstream may accept.

        // THE SEEDED TIER. Every name the compiler supplies rather than a
        // module declaring it — shapes (`Tuple2`, `Maybe`), arity-only
        // constructors (`Set`, `Map`), opaque handles (`STRef`, `World`) and
        // builtin signatures (`runST`).
        //
        // DISJOINT by construction: a name is seeded only when NO module
        // declares it, so a user `data Tuple2` adds a SECOND entity instead of
        // replacing this one (measured: the two tables overlapped on `Tape`).
        //
        // Each seeded name is recorded TWICE from one source below: as the
        // `Compiler` module's declaration (its OWNER, and therefore its path)
        // and as a capability view. The view is derived in the same loop, so
        // the two can never disagree about which names are seeded.
        // THE `Compiler` MODULE, and every seeded name is ITS declaration.
        //
        // This is the whole seeding step: one module, filled from the tables the
        // compiler assembles in Rust (`ctor_kinds`, `data_types`, the builtin
        // signatures). There is no `seeded` buffer and no `declared` guard,
        // because there is nothing to filter — measured, the guard skipped ZERO
        // names once `Compiler` is created FIRST: every other module is
        // compiled after it, so none of them can already own a seeded name.
        //
        // Giving these names an owner is what makes `<module>.<name>` an
        // identity (Haskell 2010 §5.5.2): a user `data Tuple2` is then a SECOND
        // entity, and the USE is `Ambiguous occurrence`, exactly as GHC 9.10.3
        // reports it.
        // THE `COMPILER` MODULE, ALREADY FILLED.
        //
        // Its names ARE the language's vocabulary, assembled by `Compiler::new`
        // against THIS environment's interner (`List`'s shape must name the
        // symbol the arena's spine uses, or two `List`s would not unify).
        // Nothing is scanned, buffered or filtered: the module states what it
        // declares, and registering is one loop.
        //
        // This is what gives each name an OWNER, and therefore a PATH
        // (`Compiler.Tuple2`). A user `data Tuple2` is then a SECOND entity, and the
        // USE is `Ambiguous occurrence` — exactly what GHC 9.10.3 reports.
        let compiler = crate::types::compiler::Compiler::new(&env.names);
        // REGISTER FIRST, then check the signatures' kinds. The check asks the
        // environment what a name's kind is, so `Tuple2 i i` cannot be validated
        // before `Tuple2` is declared — measured: it reported `too many arguments
        // in (i, i); Tuple2 has kind *`.
        // ---- `RLC.prim`: the hidden UNLIFTED primitive types --------------
        //
        // The BOTTOM of the graph: `Int#`, `Double#`, `Char#`, `ByteArray#`,
        // `State#`, `Array#`, `MutableArray#` declare nothing here, so this
        // module depends on NOTHING. That is what makes the layers acyclic:
        //
        //     RLC.prim        -> nothing
        //     RLC.base        -> RLC.prim    the lifted types and the primitives
        //     RLC.Internal.ST -> RLC.prim + RLC.base
        //     Prelude         -> RLC.base + RLC.Internal.ST + RLC.Classes
        //
        // MEASURED why the other order cannot work: a module ABOVE `RLC.base`
        // holding the lifted types needed `RLC.base` for `Int#` in
        // `data Int = I# Int#`, while `RLC.base` needed it for `Int` in
        // `__show_int :: Int -> Char` — two real edges and no order.
        let unlifted_module = env.begin_named_module(UNLIFTED_MODULE);
        for (name, kind) in compiler.kinds.iter() {
            if crate::types::compiler::is_unlifted_primitive(name) {
                env.bind(name, unlifted_module, kind.clone())
                    .unwrap_or_else(|e| panic!("`Unlifted` declares `{name}` twice: {e}"));
            }
        }
        // ---- `RLC.base`: the language's vocabulary and its primitives -----
        //
        // Registered BEFORE `RLC.Internal.ST` (which imports it), so the ST
        // family's declarations and instances resolve `Tuple2`, `Int`, `Bool`,
        // `Ordering`, `Ratio` and every other `RLC.base` name in their own
        // module's scope (Haskell 2010 §5.5.2).
        let compiler_module = env.begin_named_module(COMPILER_MODULE);
        env.add_import(compiler_module, unlifted_module);
        for (name, kind) in compiler.kinds.iter() {
            // The UNLIFTED types live one layer below (`RLC.prim`); the `ST`
            // family is bound in `RLC.Internal.ST` above this module.
            if crate::types::compiler::is_unlifted_primitive(name)
                || crate::types::compiler::is_st_family(name)
            {
                continue;
            }
            // Same rule one module down: `RLC.base` declares the types whose
            // field types name `RLC.base`'s and `RLC.prim`'s vocabulary.
            let mut kind = kind.clone();
            if let NameKind::Newtype(info) = &mut kind {
                info.owner = compiler_module;
            }
            if let NameKind::Sum {
                data: DataInfo::Data(cs),
                ..
            } = &mut kind
            {
                for ctor in cs.iter_mut() {
                    for f in &mut ctor.fields {
                        Self::stamp_shape_owner_impl(&mut f.ty, compiler_module);
                    }
                }
            }
            env.bind(name, compiler_module, kind)
                .unwrap_or_else(|e| panic!("the compiler module declares `{name}` twice: {e}"));
        }
        // The compiler's own DEFINITIONS, assembled in Rust (see
        // [`Compiler::defs`]): they are ordinary `Decl::Foreign` kernels whose
        // bodies are kernel spellings, so registering them needs no parser and
        // no `#` in any text.
        // Registered through the ORDINARY path, which is what puts each name in
        // the VALUE space (`NameKind::Value`) as well as giving it a body.
        // Appending to `module.bodies` alone left `resolve(name, Value)` at
        // `Unknown` — measured: `integerFromBytes` was `unknown … in value
        // lowering` while its body sat in the module.
        let mut compiler_defs = compiler.defs;
        // THE TUPLE FAMILY, DECLARED (Haskell 2010 §6.1.6).
        //
        // Each arity is its own type constructor, and §4.3.3 gives a declared
        // type the instances of the classes its `deriving` clause names. Both
        // facts are stated HERE, as a `Decl::Data` per arity — the same route a
        // source `data` takes — rather than as a Rust SHAPE plus a generation
        // pass. A shape has no declaration, so it has no clause, which is what
        // forced the second mechanism.
        //
        // The FIELDS are the declaration's own parameters in positional order,
        // which converts to `Var(1)`, `Var(2)`, … — exactly the placeholders
        // every pattern-substitution site reads (`placeholders_resolved`,
        // `bind_pattern_vars`, `scrutinee_args`).
        for arity in 2..=crate::types::ty::TUPLE_MAX_ARITY {
            let tyvars: Vec<String> = (1..=arity).map(|i| format!("t{i}")).collect();
            compiler_defs.push(Decl::Data {
                module: compiler_module,
                name: crate::types::ty::tuple_name(arity),
                tyvars: tyvars.clone(),
                ctors: vec![crate::ast::Constructor {
                    name: crate::types::ty::tuple_ctor_name(arity),
                    fields: tyvars
                        .iter()
                        .map(|t| (None, crate::ast::TypeExpr::TName(t.clone()), false))
                        .collect(),
                    is_record: false,
                }],
                // `Eq`/`Ord` are DERIVED from this declaration's shape by
                // `derived_bodies` (§4.3.3). `Show` is NOT in the clause yet:
                // its body must call `show` on each component, which the
                // generic generator does not build — see `derive_tuple_show`.
                deriving: vec!["Eq".to_string(), "Ord".to_string(), "Show".to_string()],
                span: crate::types::ty::Span::new(0, 0),
            });
        }
        // The `RLC.base` module's own declarations carry their owner too. A
        // `Decl::Builtin` is assembled in Rust and has NO span, so this field is
        // the ONLY way to say which module wrote it.
        for d in compiler_defs.iter_mut() {
            d.set_module(compiler_module);
        }
        env.register_decls_into(compiler_module, &compiler_defs)
            .unwrap_or_else(|e| panic!("a compiler definition is ill-formed: {e}"));
        if let Some(module) = env.modules.get_mut(&compiler_module) {
            module.bodies.extend(compiler_defs);
        }
        // `RLC.base` was created BEFORE its declarations existed (the module is
        // the frame they are registered into), so its surface and its OWN scheme
        // table are stated NOW.
        //
        // A `Decl::Builtin` states its type in `sig` and no inference pass ever
        // sees it, so its scheme must be derived here — MEASURED without this,
        // `Compiler.values` was EMPTY while the module declared 203 names, so a
        // seeding pass could not see `__show_int` or `integerFromBytes`.
        {
            let sigs: Vec<(String, crate::ast::TypeExpr)> = env
                .modules
                .get(&compiler_module)
                .map(|m| {
                    m.bodies
                        .iter()
                        .filter_map(|d| match d {
                            Decl::Foreign { name, sig, .. } => Some((name.clone(), sig.clone())),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let schemes: Vec<(String, Scheme)> = sigs
                .iter()
                .filter_map(|(n, sig)| {
                    crate::types::infer::builtin_scheme_for(&env, compiler_module, n, sig)
                })
                .collect();
            if let Some(module) = env.modules.get_mut(&compiler_module) {
                crate::types::infer::fill_module_values_builtin(module, &schemes);
            }
            let mut listed: Vec<String> = env
                .symbols
                .get(&compiler_module)
                .map(|syms| syms.declared.keys().map(|(n, _)| n.clone()).collect())
                .unwrap_or_default();
            listed.sort();
            listed.dedup();
            env.set_module_exports(compiler_module, Some(listed));
        }
        // ---- `RLC.Internal.ST`: the `ST` family and its instances ---------
        //
        // Declared AFTER `RLC.base`, which it imports: `ST`, `STRef`, `STArray`
        // and `STBuffer` are `RLC.Internal.ST`'s declarations, not the primitive
        // module's (GHC: `ST` is `ghc-internal:GHC.Internal.ST`, while only
        // `State#` is `ghc-prim:GHC.Prim`). The module imports both `RLC.prim`
        // (`State#`) and `RLC.base` (`Tuple2`, `Int`, the classes its instances
        // name), so every name its declarations and Rust-built instance bodies
        // use resolves in its own scope (Haskell 2010 §5.5.2).
        let internal_st_module = env.begin_named_module(INTERNAL_ST_MODULE);
        env.add_import(internal_st_module, unlifted_module);
        env.add_import(internal_st_module, compiler_module);
        for (name, kind) in compiler.kinds.iter() {
            if !crate::types::compiler::is_st_family(name) {
                continue;
            }
            // STAMP THE OWNER AT THE BINDING SITE.
            //
            // `ST`'s field type is `State# s -> Tuple2 (State# s) a`, written by
            // NO source text — it is built in Rust and then BOUND here. This is
            // therefore the moment its provenance becomes a fact: the module
            // that declares it is the scope its own field must resolve in, and
            // leaving it at `ModuleId::default()` sent that resolution to
            // "whoever is reading" — measured as `data Tuple2 = MyPair Double`
            // collapsing the field to `Con(Tuple2, [])`.
            let mut kind = kind.clone();
            if let NameKind::Newtype(info) = &mut kind {
                info.owner = internal_st_module;
            }
            if let NameKind::Sum {
                data: DataInfo::Data(cs),
                ..
            } = &mut kind
            {
                for ctor in cs.iter_mut() {
                    for f in &mut ctor.fields {
                        Self::stamp_shape_owner_impl(&mut f.ty, internal_st_module);
                    }
                }
            }
            env.bind(name, internal_st_module, kind)
                .unwrap_or_else(|e| panic!("`RLC.Internal.ST` declares `{name}` twice: {e}"));
        }
        // Its instances (the Rust-built `Functor`/`Applicative`/`Monad` bodies)
        // are registered after the family's own types exist, so head expansion
        // and method qualification resolve `ST` and `Tuple2` in this module.
        // Leaving registration to the registry made a SECOND module of the same
        // name (measured: `Prelude` imported the empty one, so `ST` resolved to
        // nothing and every `do` in `ST` reported `cannot resolve method '>>='`).
        let mut internal_st_bodies = crate::types::compiler::st_family_instances();
        for d in internal_st_bodies.iter_mut() {
            // ADOPT, not `set_module`: the difference is the PATTERNS.
            //
            // `set_module` stamps `Decl::module` and nothing else, while `adopt`
            // also walks the tree and gives each constructor pattern the module
            // whose text wrote it (Haskell 2010 §5.5.2). MEASURED, and it is the
            // whole `IO`-works-but-`ST`-does-not asymmetry: `instance Monad IO`
            // is written in the Prelude TEXT and reaches `adopt` through
            // `import_module`, while these three instances are built in RUST —
            // so their `(st, a)` patterns carried `owner = 0` and were resolved
            // in the READER's scope, where a program's
            // `data Tuple2 = MyPair Double` answered with arity 0.
            d.adopt(internal_st_module);
        }
        env.register_decls_into(internal_st_module, &internal_st_bodies)
            .unwrap_or_else(|e| panic!("`RLC.Internal.ST` is ill-formed: {e}"));
        // The Rust-built instance bodies and the family's declarations are held
        // to the same contract a source module's type positions are.
        if let Err(e) = env.validate_type_names(&internal_st_bodies, internal_st_module) {
            panic!("`RLC.Internal.ST` is ill-typed: {e}");
        }
        for decl in &internal_st_bodies {
            if let Decl::Instance {
                class, head, span, ..
            } = decl
            {
                if let Err(e) = env.check_instance_head(class, head, internal_st_module, *span) {
                    panic!("`RLC.Internal.ST` instance head is ill-kinded: {e}");
                }
            }
        }
        for (name, kind) in compiler.kinds.iter() {
            if !crate::types::compiler::is_st_family(name) {
                continue;
            }
            if let NameKind::Newtype(info) = kind {
                if let Err(e) = env.validate_type_expr(
                    &info.target,
                    &info.tyvars,
                    internal_st_module,
                    Span::new(0, 0),
                ) {
                    panic!("`RLC.Internal.ST` declaration `{name}` is ill-typed: {e}");
                }
            }
        }
        if let Some(module) = env.modules.get_mut(&internal_st_module) {
            module.bodies.extend(internal_st_bodies);
        }
        env.imported_modules.insert(INTERNAL_ST_MODULE.to_string());
        // ---- `primitives`: THE LIFTED LANGUAGE TYPES ---------------------
        //
        // Haskell 2010 §6.1 gives a program these names — `Int`, `Integer`,
        // `Char`, `Double`, `Bool`, `Maybe`, `Either`, `Ordering`, `IO`,
        // `String`, the tuples, `()`, `[]`, `Array` — and §6.1 gives it NO
        // unlifted name and no primitive value constructor. The two sets must
        // therefore live in DIFFERENT modules, or hiding the representation
        // also hides the language:
        //
        //   * `RLC.base`  — the REPRESENTATION: `Int#`, `ByteArray#`, `Char#`,
        //                   `I#`, `D#`, `C#`, `IS`, `IP`, `IN`, `__*`.
        //   * `primitives` — the LIFTED types a program may name.
        //
        // `primitives` is imported IMPLICITLY BY EVERY MODULE (§5.6.1's role for
        // the Prelude's own vocabulary), which is what lets a program, the
        // Prelude and `RLC.base` itself see `Int` while `Int#` stays out of
        // reach. A module that wants the representation must import `RLC.base`
        // explicitly, and only the compiler's own modules do.

        // THE COMPILER MODULES, BY RECURSION.
        //
        // One entry point — the LAST module in the chain — and the recursion
        // does the rest: `Rill` asks for `prelude`, which asks for
        // `primitives`, which asks for `Compiler`. That is the same rule every
        // user module follows, so the order is the dependency graph's, not a
        // list's: no module is compiled before something it needs.
        //
        // `Compiler` already exists (above), so the recursion stops there.
        // EVERY carried module is COMPILED; only ONE is IMPORTED.
        //
        // These are different acts and conflating them is what made `Data.Array`
        // impossible to place: it must EXIST so that `import Data.Array` can
        // find it, and it must not be in `implicit_imports` because §5.6.1 gives
        // a compilation unit exactly one module. Compiling the whole registry
        // satisfies both.
        //
        // RECURSION does the ordering (`compile_embedded_module` compiles a
        // module's dependencies first), so the loop below is a SET, not an
        // order — which is why `Data.Array` can depend on `Compiler` while
        // appearing before it in the list.
        if let Err(e) = env.compile_builtin_text_modules(mode) {
            panic!("a compiler-owned module must compile: {e}");
        }
        // NOW the superclass requirement can be checked: the classes and
        // instances exist. The earlier call site ran on empty tables and
        // silently passed — measured.
        let names: Vec<String> = env
            .builtin_modules
            .iter()
            .map(|m| m.name.to_string())
            .collect();
        for name in names {
            if let Some(root_id) = env.module_named(&name) {
                env.require_superclass_instances(root_id);
            }
        }
        // EVERY compiler-built signature and definition is held to the SAME
        // contract a source module's type positions are: names must resolve,
        // signatures must be well kinded, and forall positions must be legal.
        // The kind walk alone checked `NameKind::Signature`s; the `Decl::Foreign`
        // signatures (which may now spell `Int#`, `Array#`, `State#` and
        // unboxed tuples) need the name + kind + forall validation too. This
        // runs once every compiler module exists, so a signature in `RLC.base`
        // may name `ST` (`RLC.Internal.ST`) and `Bool` (`RLC.Classes`).
        {
            let c = env.module_named(COMPILER_MODULE).expect("RLC.base exists");
            let mut to_validate: Vec<Decl> = Vec::new();
            if let Some(module) = env.modules.get(&c) {
                to_validate.extend(
                    module
                        .bodies
                        .iter()
                        .filter(|d| matches!(d, Decl::Foreign { .. } | Decl::Data { .. }))
                        .cloned(),
                );
            }
            if let Err(e) = env.validate_type_names(&to_validate, c) {
                panic!("a compiler declaration is ill-typed: {e}");
            }
        }

        env
    }

    /// Register declaration decls (`typeclass`/`instance`/`foreign`) into the
    /// env. Extracted from inference phase 1 so the category prelude (parsed in
    /// [`Self::with_builtins`]) and user declarations share one registration
    /// path.
    /// Register `decls` into a FRESH module, returning its id.
    ///
    /// The convenience for a caller that has no frame of its own (a test, a
    /// one-off probe): it allocates one and hands it back, so the caller can
    /// resolve against it. Production paths pass their frame to
    /// [`Self::register_decls_into`].
    pub fn register_decls(&mut self, decls: &[Decl]) -> Result<ModuleId, CompileError> {
        let module = self.begin_named_module("<registered>");
        // The module's BODIES, beside the names it owns. Registering only the
        // names left a module whose declarations could be resolved but not
        // READ — and a `deriving` clause or a constrained signature lives on
        // the declaration, not on the name.
        let mut stamped: Vec<Decl> = decls.to_vec();
        for d in stamped.iter_mut() {
            d.set_module(module);
        }
        // The SAME entry point a source module takes, with the same checks
        // (kinded type positions, instance heads). This is a convenience for
        // callers that hold declarations rather than text; it is not a second
        // registration path.
        let stamped = import_module(self, module, stamped, DeclTrust::User)?;
        if let Some(info) = self.modules.get_mut(&module) {
            info.bodies = stamped;
        }
        Ok(module)
    }

    /// Register `decls` into the module `module`.
    /// Register one fragment's declarations into `module`.
    ///
    /// THE only registration path. A compiler-owned module (`PRELUDE`,
    /// the FFI catalog) and a user module are fragments in the
    /// same sense — Haskell 2010 §5 defines a module by what it declares, not by
    /// who wrote it — so both go through this function, in this order. Any
    /// difference between the two would be a defect, not a design.
    ///
    /// The steps are ordered by what each one READS:
    ///
    /// 1. **Synonyms and newtypes.** An instance HEAD may name one (`type B =
    ///    []; instance Functor B`), and a head is keyed by the type it EXPANDS
    ///    to, so the alias has to exist before an instance mentioning it is
    ///    keyed. A synonym is transparent (Haskell 2010 §4.1.2).
    /// 2. **Data type NAMES.** A bare instance head is quantified over its
    ///    parameters only if the constructor's ARITY is known
    ///    (`instance Monoid [a]` vs `instance Ix (Tuple2 Int Int)`), so the names
    ///    must exist before the instances are read. They must also exist before
    ///    any field is converted, so a declaration can name itself and its
    ///    siblings (Haskell 2010 allows recursive data types).
    /// 3. **Classes and instances.** Read the arity from step 2.
    /// 4. **Data type BODIES.** Fill in the placeholders from step 2, now that
    ///    synonyms exist, so `data P = P { x: Angles }` resolves `Angles`.
    pub fn register_decls_into(
        &mut self,
        module: ModuleId,
        decls: &[Decl],
    ) -> Result<(), CompileError> {
        // A user definition SHADOWS a compiler-owned one of the same name, and
        // the shadowing must reach THIS registry, not only the decl list. A
        // Prelude constrained definition (`gcd :: Integral a => …`) leaves its
        // signature here; a user `gcd a b = 99` carries none, so keeping the
        // Prelude entry made lowering read a signature off a node that has no
        // signature and panic (`lower_constrained_apply`).
        for decl in decls {
            if matches!(decl, Decl::Eval { .. }) {}
        }
        // 1. Synonyms first: an instance HEAD may name one (`type B = [];
        // instance Functor B`), and the head is keyed by the type it EXPANDS
        // to, so the alias has to be in the registry before an instance that
        // mentions it is keyed. A synonym is transparent (Haskell 2010 §4.1.2).
        for decl in decls {
            match decl {
                Decl::TypeAlias { name, target, .. } => {
                    self.bind(name, module, NameKind::Alias(target.clone()))?;
                }
                Decl::Newtype {
                    name,
                    tyvars,
                    ctor,
                    field,
                    target,
                    ..
                } => {
                    let info = NewtypeInfo {
                        // The module whose text holds this declaration — the scope its
                        // field type must be resolved in.
                        owner: module,
                        tyvars: tyvars.clone(),
                        ctor: ctor.clone(),
                        target: target.clone(),
                        field: field.clone(),
                    };
                    self.bind(name, module, NameKind::Newtype(info.clone()))?;
                    // The constructor is a name in its own right, so record the
                    // reverse lookup every constructor resolver needs.
                    // The wrapper takes type arguments, so it has a kind: the
                    // same ONE arity answer every other constructor uses.
                    if !tyvars.is_empty() {}
                }
                _ => {}
            }
        }
        // 2. The fragment's data/abstract type NAMES, before anything reads an
        //    arity or converts a field.
        self.register_data_type_names(module, decls)?;
        for decl in decls {
            match decl {
                Decl::Class {
                    name,
                    var,
                    supers,
                    methods,
                    defaults,
                    ..
                } => {
                    // BIND THE METHOD NAMES BEFORE THE DEFAULTS ARE QUALIFIED.
                    //
                    // A class default body names the class's OTHER methods —
                    // `compare x y = if x < y then …` — and qualification
                    // resolves each name from this module. Binding the methods
                    // only AFTER the defaults were qualified meant the name was
                    // not yet declared anywhere, so it stayed UNQUALIFIED and was
                    // later inlined in whatever module needed the dictionary.
                    // MEASURED: `(<=)`'s default reaches `compare`, whose body
                    // names `(<)`; unqualified, `Ord Double`'s `(<) x y =
                    // __lt_double x y` was inlined with the CALLER's scope and a
                    // program reported `unknown identifier __lt_double`.
                    let class_name = name.clone();
                    for (method, msig) in methods.iter() {
                        // THE METHOD'S SCHEME, built exactly as §4.1.2 describes:
                        // its signature with the class variable as the quantified
                        // variable and `C v` as the context (§4.3.1 puts the
                        // signature in the class). One scheme per name is what
                        // makes a method an ordinary binding downstream.
                        let scheme = self.method_scheme(module, var, &class_name, msig);
                        self.bind(
                            method,
                            module,
                            NameKind::Method {
                                class: class_name.clone(),
                                scheme,
                            },
                        )?;
                    }
                    let info = ClassInfo {
                        var: var.clone(),
                        arity: methods
                            .iter()
                            .map(|(_, sig)| Self::class_var_arity(var, sig))
                            .max()
                            .unwrap_or(0),
                        // Direct superclasses, in declaration order.
                        superclasses: supers.clone(),
                        methods: methods.clone(),
                        defaults: defaults
                            .iter()
                            .map(|(m, b)| {
                                // Capped by the method's DECLARED arity: a default
                                // body may legitimately be a λ beyond the head
                                // (`m : a -> a -> a = \x -> \y -> e` is two, but
                                // a returned function's λ is NOT a parameter).
                                let arity = methods
                                    .iter()
                                    .find(|(n, _)| n == m)
                                    .map(|(_, sig)| sig.arg_count())
                                    .unwrap_or(usize::MAX);
                                let bound: std::collections::HashSet<String> =
                                    lambda_param_names(b, arity).into_iter().collect();
                                (
                                    m.clone(),
                                    (
                                        lambda_param_names(b, arity),
                                        crate::lower::qualify_body(b, module, self, &bound),
                                    ),
                                )
                            })
                            .collect(),
                    };
                    // Every METHOD is a name of its own in the VALUE space
                    // (Haskell 2010 §1.4: `show` is an expression-level name).
                    // They are bound ABOVE, before the defaults were qualified
                    // (a default names its siblings); binding them is also what
                    // lets a second `class Show` collide at the use
                    // (`Ambiguous occurrence`) instead of silently replacing the
                    // first.
                    self.bind(name, module, NameKind::Class(info))?;
                }
                Decl::Instance {
                    class,
                    head,
                    ty,
                    constraints,
                    head_args,
                    method_bodies,
                    ..
                } => {
                    let mut methods: HashMap<String, (Vec<String>, Expr)> = HashMap::new();
                    for (mname, body) in method_bodies {
                        let bindings = lambda_param_names(&body, usize::MAX);
                        // QUALIFY THE BODY WITH THIS MODULE — ONCE, HERE.
                        //
                        // A method body is written in ONE module and is inlined
                        // wherever a dictionary is needed, so its free names
                        // denote `module`'s entities and never the caller's
                        // (§5.5.2: an inlining site is not a scope). Recording
                        // that ON THE NODE is what lets every inline path — and
                        // there are several — be correct without any of them
                        // knowing about it.
                        //
                        // MEASURED, and the reason this is HERE rather than at
                        // the inline sites: `Show Double`'s body is
                        // `\x -> __show_double x`, written in `prelude`, and
                        // `__show_double` is declared by `Compiler` — reachable
                        // from `prelude`, NOT from a program. Unqualified, the
                        // inlined body reported "unknown collection op
                        // `__show_double`" from whichever module happened to be
                        // compiling.
                        let bound: std::collections::HashSet<String> =
                            bindings.iter().cloned().collect();
                        let body = crate::lower::qualify_body(&body, module, self, &bound);
                        methods.insert(mname.clone(), (bindings, body));
                    }
                    // A synonym is TRANSPARENT in an instance head too: `type B
                    // = List; instance Slf B` is the instance for `List`, so
                    // the registry key is the EXPANDED head's. Without this the
                    // entry sits under the alias name and no dispatch by the
                    // real type can ever find it.
                    let (head, ty, head_args) = self.expand_instance_head(head, ty, head_args);
                    // Is the head UNIVERSALLY quantified over its parameters?
                    //
                    // Measured on GHC 9.10.3: `instance Monoid [a]` means "for
                    // every `a`", and covers `[Int]`, `[Double]`, …; `instance
                    // Ix (Tuple2 Int Int)` names ONE type. The two are
                    // indistinguishable from `head` + `head_args` (both have
                    // `head_args == []`), so the answer is computed HERE, where
                    // the source shape is still visible.
                    //
                    // A BARE name (`TName`) of a constructor that TAKES
                    // parameters is the quantified form — `instance Monoid List`
                    // in rill is the spelling of `instance Monoid [a]`. A name
                    // with no parameters (`Int`, `Double`) quantifies over
                    // nothing, and an APPLIED head (`TApp`) fixes its arguments,
                    // so neither is quantified.
                    // A head is QUANTIFIED only when it is a BARE constructor
                    // AND that constructor takes at least one parameter, AND
                    // the instance is declared over the constructor (kind
                    // `* -> *`) rather than over a saturated type — `instance
                    // Monad IO` declares `IO` (one parameter, kind `* -> *`)
                    // and IS quantified (`IO a` for every `a`), exactly like
                    // `instance Monoid List`. The distinguishing fact is the
                    // CONSTRUCTOR's arity at the instance's kind: a bare name
                    // whose arity is 0 (`instance Monoid Double`) quantifies
                    // over nothing.
                    // A SYNONYM in the head names its target, so the instance
                    // is keyed by what it EXPANDS to: `type B = []; instance
                    // Slf B` is `instance Slf []` (GHC's canonical use of the
                    // feature). The parser cannot do this — it has no synonym
                    // table yet — so the expansion happens here, where every
                    // alias is registered. One helper does it, so the head and
                    // the key it is stored under can never disagree.
                    let (head, ty, head_args) = self.expand_instance_head(&head, &ty, &head_args);
                    let head_quantified = matches!(&head, crate::ast::TypeExpr::TName(n)
                        if self.type_ctor_arity(n).is_some_and(|k| k > 0));
                    // Recorded on the module that DECLARED it (provenance: a
                    // user instance must not destroy a Prelude one), and found
                    // through `instance_of`, which searches every module because
                    // instance selection is global in Haskell 2010.
                    let instance_info = InstanceInfo {
                        class: class.clone(),
                        head,
                        ty: ty.clone(),
                        constraints: constraints.clone(),
                        head_args,
                        head_quantified,
                        // A body-less declaration means "the class's
                        // methods are compiler kernels for this type"
                        // (`instance Num Int where { }`). `Enum Int` is the
                        // Report's MINIMAL-complete case: `toEnum`/`fromEnum`
                        // are kernels while `succ`/`pred` are class DEFAULTs,
                        // so this flag no longer decides dispatch on its own
                        // — the per-method `kernels::kernel_for_method` check
                        // does. Keeping it true for a body-less declaration
                        // preserves the `Num`/`Fractional` meaning.
                        primitive: methods.is_empty(),
                        methods,
                        // Written by the module declaring it (§5.5.2).
                        owner: module,
                        // A declaration registered here comes from user
                        // source; `register_prelude` flips the flag for the
                        // prelude fragments it registers.
                        from_prelude: false,
                    };
                    // Haskell 2010 §4.3.2: instance declarations are GLOBAL,
                    // so a second declaration for the same `(class, type)` is a
                    // DUPLICATE — and `Prelude` is always in scope, so a user
                    // `instance Monad IO` collides with the prelude's.
                    //
                    // MEASURED on GHC 9.10.3 (`-XHaskell2010`):
                    // `instance Monad IO where …` in a module that imports
                    // Prelude is
                    //   `Duplicate instance declarations:
                    //      instance Monad IO -- Defined at …
                    //      instance Monad IO -- Defined in 'GHC.Internal.Base'`
                    // while a self-recursive METHOD body (`instance C Int where
                    // m x = m x`) is LEGAL — so the duplicate check is about
                    // NAMES, never about what the bodies do.
                    //
                    // The search is the import-chain walk `instance_of` already
                    // performs for selection (own module, then imports
                    // transitively), which is the same order `resolve` uses for
                    // names. It must run BEFORE the insert, because the insert
                    // would otherwise silently overwrite.
                    //
                    // A module may re-register its OWN instance when the same
                    // declaration is processed twice (the prelude's fragments are
                    // registered from source and then validated); only a
                    // DIFFERENT module's declaration is a duplicate.
                    // Haskell 2010 §4.3.2: instance selection is GLOBAL, so two
                    // declarations for one `(class, type)` are a duplicate. The
                    // check runs in the two steps the language needs:
                    //
                    //  1. the module's OWN table — a second declaration in the
                    //     same module;
                    //  2. the DEPENDENCIES — `Prelude` is always in scope, so a
                    //     user `instance Monad IO` collides with the prelude's.
                    //
                    // MEASURED on GHC 9.10.3 (`-XHaskell2010`):
                    // `instance Monad IO` under an implicit Prelude import is
                    //   `Duplicate instance declarations:
                    //      instance Monad IO -- Defined at …
                    //      instance Monad IO -- Defined in 'GHC.Internal.Base'`
                    // while a self-recursive METHOD body (`instance C Int where
                    // m x = m x`) is LEGAL — so duplicates are about NAMES, and
                    // never about what a body does.
                    //
                    // A DERIVED instance (a `deriving` artefact) is not a
                    // declaration and must not raise here: it is generated into
                    // the owning module's table by `insert_derived`, which is
                    // idempotent for its own key.
                    let own = self
                        .symbols
                        .get(&module)
                        .and_then(|syms| syms.instances.get(&class.to_string()))
                        .is_some_and(|by_ty| by_ty.contains_key(&ty));
                    if own {
                        return Err(CompileError::Type {
                            msg: format!(
                                "Duplicate instance declarations: instance {class} {ty} \
                                 is already declared in this module"
                            ),
                            span: Span::new(0, 0),
                        });
                    }
                    // Step 2 is scoped to the module's own DECLARATIONS, so a
                    // dependency's instance is a duplicate only when the
                    // dependency genuinely declares it — a derived marker in a
                    // dependency is a compiler artefact, not a declaration.
                    //
                    // A dependency's instance is a duplicate only when it is an
                    // instance of the SAME CLASS — identity is `(module, name)`
                    // (Haskell 2010 §5.5.2), not the spelling. A user who
                    // declares his OWN `typeclass Arrow` and then
                    // `instance Arrow (Kleisli m)` is NOT re-declaring the
                    // Prelude's `Arrow`; comparing the class's OWNING MODULE is
                    // what tells the two apart.
                    //
                    // MEASURED: `class_owner` is module 5 (the user's `Arrow`)
                    // while the visible instance belongs to module 2 (the
                    // Prelude's) — different classes, not a duplicate. For
                    // `instance Monad IO` both are module 2 — the same class, a
                    // real duplicate, exactly as GHC reports it.
                    // The CLASS IDENTITY is the declaration binding each side
                    // resolves to (§5.5.2), compared as seen from ITS OWN
                    // module: the user's `Monad` resolves to the class layer's
                    // `Monad`, and the dependency instance's `Monad` resolves
                    // there too — the same class, so a duplicate. A user who
                    // declares his OWN `class Arrow` resolves to his module
                    // while the Prelude's instance resolves to the Prelude's
                    // `Arrow`, so the two are different classes and the
                    // declaration is legal.
                    let class_owner = match self.resolve(&class, NameSpace::TyCon, module) {
                        Resolution::Declared(b) => Some(b.module),
                        _ => None,
                    };
                    if let Some(owner) = self.instance_owner_in_deps(&class, &ty, module) {
                        let dep_class_owner = match self.resolve(&class, NameSpace::TyCon, owner) {
                            Resolution::Declared(b) => Some(b.module),
                            _ => None,
                        };
                        if class_owner.is_some() && class_owner == dep_class_owner {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "Duplicate instance declarations: instance {class} {ty} \
                                     is already declared in `{}`",
                                    self.module_name(owner)
                                ),
                                span: Span::new(0, 0),
                            });
                        }
                    }
                    self.symbols
                        .entry(module)
                        .or_default()
                        .instances
                        .entry(class.clone())
                        .or_default()
                        .insert(ty.clone(), instance_info);
                }
                // A `foreign` declaration is a VALUE binding whose body the
                // compiler supplies. Binding its NAME is what lets
                // `resolve(name, Value, from)` answer for it — the defect
                // `foreign_sig`'s own doc records ("`resolve(\"sine\")` answered
                // `Unknown` because a `foreign` declaration never bound its
                // NAME") was the missing binding, not a missing walk.
                Decl::Foreign { name, sig, .. } => {
                    self.bind(
                        name,
                        module,
                        NameKind::Value {
                            arity: sig.arg_types().len(),
                        },
                    )?;
                }
                // A LANGUAGE PRIMITIVE binds its name like any other value, so
                // `resolve(name, Value, from)` answers for it and §5.5.2 scopes
                // it to the modules that can see `Compiler`. That is the whole
                // protection a primitive needs — no private AST node (measured:
                // with a program redeclaring a `Compiler` name, `resolve` FROM
                // the prelude still answers `Compiler`).
                Decl::Foreign { name, sig, .. } => {
                    self.bind(
                        name,
                        module,
                        NameKind::Value {
                            arity: sig.arg_types().len(),
                        },
                    )?;
                }
                // A class-constrained definition (`mk :: Ix i => …`, also under
                // a `forall` binder): register it for per-call-site
                // specialization. Its body is NOT typed here (nor by the eager
                // body pass) — the class variable is abstract until a call site
                // solves it.
                Decl::Eval {
                    name,
                    sig: Some(sig),
                    body,
                    where_decls,
                    ..
                } if crate::types::infer::is_constrained_sig(sig) => {
                    // The registry stores the SIGNATURE and nothing else. The
                    // former `ConstrainedDef` repeated the definition's body,
                    // parameters and `where` block — all of which the `Decl::Eval`
                    // itself carries (parameters as its body's leading λ-nest,
                    // Haskell 2010 §4.4.3.1), and which
                    // `decl_head_params` borrows on demand. The signature is
                    // the ONE piece `TypeEnv` has no other way to reach (it does
                    // not hold the program's `Decl`s), so it is kept here.
                    //
                    // The NAME is bound like any other value definition: a
                    // constrained definition is a value, and OD-130's whole
                    // point is that every value name has ONE owner and ONE
                    // lookup. Leaving it unbound is what made `resolve` answer
                    // `Unknown` for `listArray`, and the separate
                    // `constrained_sig` walk existed only to work around it.
                    self.bind(
                        name,
                        module,
                        NameKind::Value {
                            arity: crate::types::infer::leading_lambda_count(body),
                        },
                    )?;
                    let _ = where_decls;
                }
                // An ordinary DEFINITION is a value binding, and this is where
                // its name enters the VALUE space. Without it every consumer of
                // a body grew its own lookup (OD-130). This arm sits AFTER the
                // constrained one, which records the signature: a constrained
                // definition is still a value name.
                Decl::Eval { name, body, .. } => {
                    self.bind(
                        name,
                        module,
                        NameKind::Value {
                            arity: crate::types::infer::leading_lambda_count(body),
                        },
                    )?;
                }
                _ => {}
            }
        }
        // 3. VALUE NAMES, BEFORE ANY BODY IS QUALIFIED.
        //
        //    `qualify_body` resolves a body's free names against THIS module's
        //    declarations (§5.5.2), and Haskell has no declaration order: a
        //    definition may name one written further down. MEASURED: the
        //    `Foldable []` instance's `length` names `foldlOverList`, which is
        //    declared AFTER the instance — the instance body was qualified
        //    first, `foldlOverList` was not a binding yet, and the reference
        //    kept the CALLER's owner, so lowering reported
        //    `unknown foldlOverList in value lowering`.
        //
        //    Binding every value name here, before the class/instance pass,
        //    makes the qualification order-independent. The later `Decl::Eval`
        //    arm re-binds the same names with the same arity, so nothing is
        //    widened: `bind` is the one place a name enters the VALUE space.
        for decl in decls {
            if let Decl::Eval { name, body, .. } = decl {
                // A name already bound by this module is the same entity.
                if matches!(
                    self.resolve(name, NameSpace::Var, module),
                    Resolution::Unknown
                ) {
                    self.bind(
                        name,
                        module,
                        NameKind::Value {
                            arity: crate::types::infer::leading_lambda_count(body),
                        },
                    )?;
                }
            }
        }
        // 4. Data type BODIES: fill the placeholders from step 2, now that the
        //    fragment's synonyms exist, so `data P = P { x: Angles }; type
        //    Angles = Double` resolves. This is the SAME step a user module
        //    takes — there is one registration path.
        self.register_data_bodies(module, decls)?;
        Ok(())
    }

    /// Register a fragment's `data`/`abstract` declarations.
    /// A caller does NOT invoke this directly any more: [`Self::register_decls_into`]
    /// runs it as its second step, for every fragment, so a compiler-owned
    /// module and a user module take exactly the same path. Haskell 2010 draws
    /// no distinction between the two — a module is a module — and neither does
    /// registration: what a fragment declares is registered the same way
    /// whether the text came from a file or from `PRELUDE`.
    ///
    /// Two ORDERING facts make this a separate STEP (not a separate code path):
    ///
    ///  * A data type's FIELD types resolve through the alias/newtype registry,
    ///    so the synonyms and newtypes of the same fragment must be registered
    ///    first — `data P = P { x: Angles }; type Angles = Double`.
    ///  * A declaration must SEE ITSELF (and its siblings) while its fields are
    ///    converted. Haskell 2010 allows a recursive data type (`data Chain =
    ///    Cons Double Chain | End Double`, GHC 9.10.3 accepts it), and a field
    ///    naming the type being declared is a NOMINAL type there, not a free
    ///    variable. `register_data_type_names` therefore binds every type name
    ///    of the fragment before any field is converted.
    fn register_data_bodies(
        &mut self,
        module: ModuleId,
        decls: &[Decl],
    ) -> Result<(), CompileError> {
        for decl in decls {
            match decl {
                Decl::Data {
                    name,
                    tyvars,
                    ctors,
                    ..
                } => {
                    let mut free: Vec<String> = Vec::new();
                    let ctors_ty: Vec<ConstructorInfo> = ctors
                        .iter()
                        .map(|c| ConstructorInfo {
                            name: c.name.clone(),
                            fields: c
                                .fields
                                .iter()
                                .map(|(fname, t, strict)| ConstructorField {
                                    name: fname.clone(),
                                    // THE DECLARATION'S OWN SCOPE. A field type
                                    // is this module's text (Haskell 2010
                                    // §5.5.2), so its names resolve HERE and not
                                    // in whoever registers or reads.
                                    ty: crate::types::infer::data_field_vty_scoped(
                                        self, tyvars, t, &mut free, module,
                                    ),
                                    strict: *strict,
                                })
                                .collect(),
                        })
                        .collect();
                    // ONE kind for every type with constructors: `Sum`. A
                    // product (`data R = R { … }`) is its one-constructor case,
                    // and `DataInfo` carries the constructors either way — no
                    // consumer ever had to tell the two spellings apart, so a
                    // second variant only invited them to try.
                    let kind = NameKind::Sum {
                        data: DataInfo::Data(ctors_ty.clone()),
                        arity: tyvars.len(),
                    };
                    // The name itself was bound by `register_data_type_names`;
                    // this REPLACES that placeholder with the real shape.
                    self.replace_placeholder(name, module, kind);
                    // Every CONSTRUCTOR is a name of its own: `data R = Mk { … }`
                    // makes `Mk` usable in expressions and patterns, and two
                    // declarations using one constructor name collide
                    // (`Multiple declarations of 'Mk'`, measured on GHC).
                    for (index, c) in ctors.iter().enumerate() {
                        // NO SKIP for a constructor spelled like its type. They
                        // are two different spaces (Haskell 2010 §1.4: `data P =
                        // P Double` declares the TYPE `P` and the CONSTRUCTOR
                        // `P`), and the registry keys by both. `Compiler`'s own
                        // builtin loop states the same rule; this one kept the
                        // skip, so a user `data P = P Double` left `P` unusable
                        // as a value — MEASURED: `f (P x) = x` reported
                        // `unknown constructor `P`` the moment `resolve` became
                        // the authority for constructor scope.
                        //
                        // A constructor names its OWNER, not a copy of its shape:
                        // it is a value-space name, so giving it the type's
                        // `DataInfo` made it indistinguishable from the type.
                        self.bind(
                            &c.name,
                            module,
                            NameKind::Constructor {
                                of: name.clone(),
                                index,
                            },
                        )?;
                    }
                    if !tyvars.is_empty() {}
                }
                Decl::Abstract { name, tyvars, .. } => {
                    // Opaque types register exactly like records for NAME
                    // resolution (so signatures may mention them), but carry no
                    // constructors or fields — inference rejects constructing,
                    // projecting, updating, and matching one. The placeholder
                    // from `register_data_type_names` is already correct.
                    if !tyvars.is_empty() {}
                    let _ = name;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Bind every TYPE name a fragment's `data`/`abstract` declarations
    /// introduce, BEFORE any field type is converted.
    ///
    /// This is what makes a declaration see itself and its siblings: fields of
    /// `data A = MkA B; data B = MkB A` are `Con("A")`/`Con("B")`, never
    /// `Var(1)`. It is also why the acyclicity walk can FIND a cycle — a
    /// self-reference stored as a variable is invisible to it (measured).
    ///
    /// The binding is a PLACEHOLDER (`DataInfo::Opaque` with the declared
    /// arity); [`Self::replace_placeholder`] puts the real shape in later.
    fn register_data_type_names(
        &mut self,
        module: ModuleId,
        decls: &[Decl],
    ) -> Result<(), CompileError> {
        for decl in decls {
            match decl {
                Decl::Data { name, tyvars, .. } => {
                    let placeholder = NameKind::Sum {
                        data: DataInfo::Opaque,
                        arity: tyvars.len(),
                    };
                    // `bind` REJECTS a duplicate, which is the check we want: a
                    // real second declaration of the same name is reported here.
                    self.bind(name, module, placeholder)?;
                }
                Decl::Abstract { name, tyvars, .. } => {
                    self.bind(
                        name,
                        module,
                        // A source `data X;` is a HANDLE: nameable, with no
                        // constructor, so no source value can build one.
                        NameKind::Handle {
                            arity: tyvars.len(),
                        },
                    )?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Put the real shape of a data declaration where
    /// [`Self::register_data_type_names`] left its placeholder.
    ///
    /// Matching on `DataInfo::Opaque` specifically means only the placeholder
    /// this pass itself installed can be replaced — a genuine second
    /// declaration never reaches here (the `bind` in
    /// `register_data_type_names` already reported it).
    fn replace_placeholder(&mut self, name: &str, module: ModuleId, kind: NameKind) {
        if let Some(binding) = self.symbols.get_mut(&module).and_then(|syms| {
            // A placeholder is always a TYPE-space entry (it stands for a
            // definition's declared type), so that is the space to replace.
            syms.declared.get_mut(&(name.to_string(), NameSpace::TyCon))
        }) {
            binding.kind = kind;
        }
    }

    /// Every declared superclass instance must EXIST, as in GHC.
    ///
    /// Measured on GHC 9.10.3: `data Box a = Box a; instance Monad Box where …`
    /// is `No instance for 'Applicative Box' arising from the superclasses of an
    /// instance declaration`, and `instance Applicative Box` without
    /// `Functor Box` fails the same way. rill used to SYNTHESISE those
    /// instances instead, which gave one `(class, type)` pair two sources of
    /// truth and made the synthesised body resolve `(>>=)` at a class variable
    /// that no instance had selected.
    ///
    /// The check runs over DECLARED superclasses, so a new tower level is
    /// covered by its declaration alone.
    /// The USER half of [`Self::require_superclass_instances`]: the same rule,
    /// reported as a normal compile error instead of a compiler-bug panic.
    /// Whether an instance KEY (`Idx`, `Tuple2 Int Int`, `List a`) names a type
    /// with a VARIABLE in it — a polymorphic head, whose superclass tower comes
    /// from its context rather than from an instance of the whole type.
    ///
    /// The key is a rendered spelling, so the test is on that spelling's words:
    /// a bare lowercase name (`a`, `m`) or a nested one (`List a`) is open.
    fn head_has_type_variables(key: &str, env: &TypeEnv, _from: ModuleId) -> bool {
        key.split_whitespace()
            .flat_map(|w| {
                w.trim_matches(|c: char| c == '(' || c == ')' || c == ',')
                    .split(',')
            })
            .any(|w| {
                let w = w.trim_matches(|c: char| c == '(' || c == ')');
                !w.is_empty()
                    && w.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                    && !env.is_type_name(w)
            })
    }

    pub(crate) fn require_user_superclass_instances(
        &self,
        decls: &[Decl],
        from: ModuleId,
    ) -> Result<(), CompileError> {
        for decl in decls {
            let Decl::Instance {
                class, ty, span, ..
            } = decl
            else {
                continue;
            };
            let Some(info) = self.class_of(class, from) else {
                continue;
            };
            for (sup, _) in &info.superclasses {
                if self.instance_of(sup.as_str(), ty.as_str(), from).is_some() {
                    continue;
                }
                // A POLYMORPHIC head's tower is supplied by its own CONTEXT, not
                // by an instance of the whole type: `instance (Ix a, Ix b) =>
                // Ix (Tuple2 a b)` gets `Ord (Tuple2 a b)` from §4.3.2's
                // context rule once `a` and `b` are `Ord`, so demanding
                // `instance Ord (Tuple2 a b)` here would be wrong. Measured on
                // GHC 9.10.3: `data Idx = Idx Double Double; instance Ix Idx` is
                // refused ("No instance for 'Ord Idx' arising from the
                // superclasses"), while the tuple instance is NOT.
                if Self::head_has_type_variables(&ty, self, from) {
                    continue;
                }
                return Err(CompileError::Type {
                    msg: format!(
                        "no instance for `{sup} {ty}`: `instance {class} {ty}` requires it as a \
                         superclass, and a superclass instance is never synthesised \
                         (GHC: `No instance for '{sup} {ty}' arising from the \
                         superclasses of an instance declaration`)"
                    ),
                    span: *span,
                });
            }
        }
        Ok(())
    }

    pub(crate) fn require_superclass_instances(&self, from: ModuleId) {
        for (class, info) in self.class_entries_from(from) {
            for (sup, _var) in &info.superclasses {
                let sup_instances = self.instances_of(sup, from);
                if sup_instances.is_empty() {
                    continue;
                }
                let class_instances = self.instances_of(class.as_str(), from);
                if class_instances.is_empty() {
                    continue;
                }
                for (head, _) in &class_instances {
                    // A superclass instance keys the same head (the class
                    // variable is the same type), so `instance Monad (ST s)`
                    // requires `instance Applicative (ST s)` under the same key.
                    if sup_instances.iter().any(|(k, _)| k == head) {
                        continue;
                    }
                    // The `Functor`/`Applicative`/`Monad` tower is EXPLICIT in
                    // this prelude, and this check is what keeps it that way.
                    // The numeric towers (`Ord ⊑ Eq`, `Real ⊑ Num`, …) are
                    // covered by `derive_eq_ord`'s structural derivation, which
                    // runs at a different point; requiring them here would
                    // report an instance the derivation is about to add.
                    if !matches!(sup.as_str(), "Functor" | "Applicative") {
                        continue;
                    }
                    panic!(
                        "compiler-owned instance `{class} {head}` has no `{sup} {head}`: a \
                         superclass instance is required, never synthesised (GHC: \
                         `No instance for '{sup} {head}' arising from the \
                         superclasses of an instance declaration`)"
                    );
                }
            }
        }
    }

    /// `Applicative T` and `Functor T`; `instance Applicative T` synthesizes
    /// `Functor T`. Explicit instances always win. The derived bodies are the
    /// standard definitions, parsed from templates. A partial head
    /// (`instance Monad (ST s)`) carries its bound head args into the derived
    /// instances so the kind check sees the same remaining arity.
    /// The transitive superclass closure of `class` (including `class` itself),
    /// in breadth-first order. Cycle-safe (a malformed declaration cannot loop).
    ///
    /// System FC: projecting the superclass fields of a dictionary repeatedly.
    pub fn entailed_classes(&self, class: &str, from: ModuleId) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut queue: Vec<String> = vec![class.to_string()];
        while let Some(c) = queue.pop() {
            if out.iter().any(|x| x == &c) {
                continue;
            }
            out.push(c.clone());
            if let Some(info) = self.class_of(&c, from) {
                for (sup, _var) in &info.superclasses {
                    if !out.iter().any(|x| x == sup) {
                        queue.push(sup.clone());
                    }
                }
            }
        }
        out
    }

    /// Whether `class` entails `target` (reflexive and transitive).
    pub fn entails(&self, class: &str, target: &str, from: ModuleId) -> bool {
        class == target
            || self
                .entailed_classes(class, from)
                .iter()
                .any(|c| c == target)
    }

    /// The kind arity of a class variable as used in a method signature: the
    /// max number of type arguments applied to the variable (`f a` -> 1,
    /// `f a b` -> 2, bare `a` -> 0). Used to typecheck `instance` heads.
    pub(crate) fn class_var_arity(var: &str, sig: &crate::ast::TypeExpr) -> usize {
        fn depth(var: &str, te: &crate::ast::TypeExpr) -> usize {
            match te {
                crate::ast::TypeExpr::TName(n) if n == var => 0,
                crate::ast::TypeExpr::TApp(head, args) if head == var => args.len(),
                crate::ast::TypeExpr::TApp(_, args) => {
                    args.iter().map(|a| depth(var, a)).max().unwrap_or(0)
                }
                crate::ast::TypeExpr::TConstrained(_, inner) => depth(var, inner),
                crate::ast::TypeExpr::TFunc(args, ret) => args
                    .iter()
                    .map(|a| depth(var, a))
                    .chain(std::iter::once(depth(var, ret)))
                    .max()
                    .unwrap_or(0),
                _ => 0,
            }
        }
        depth(var, sig)
    }

    /// The index of the argument in a method signature whose type applies the
    /// class variable (`f a` in `fmap: (a -> b) -> f a -> f b`). The instance
    /// is selected by that argument's concrete type. `None` for arity-0
    /// signatures (bare class var).
    pub(crate) fn class_var_arg_index(
        &self,
        sig: &crate::ast::TypeExpr,
        class_var: &str,
    ) -> Option<usize> {
        match sig {
            crate::ast::TypeExpr::TConstrained(_, inner) => {
                self.class_var_arg_index(inner, class_var)
            }
            crate::ast::TypeExpr::TFunc(args, _) => args
                .iter()
                .position(|a| matches!(a, crate::ast::TypeExpr::TApp(h, _) if h == class_var)),
            _ => None,
        }
    }

    /// Solve an arity-0 class variable from a method call's selector argument:
    /// unify the method's class-var parameter pattern (`Tuple2 i i`) against the
    /// selector's concrete value type (`Tuple2 Int Int` → `i := Int`).
    ///
    /// This is what makes `Ix Int` and `Ix (Tuple2 Int Int)` dispatch distinctly:
    /// the selector's head constructor (`Tuple2`) cannot tell them apart, but the
    /// SOLVED class variable's full type can (render it with
    /// [`value_type_key`]). `class_var_var` must be a fresh id the caller's
    /// `fresh` supply will not reissue.
    /// Which registered instance of `class` satisfies this call.
    ///
    /// This is the ONE question instance selection asks: "given the parameter
    /// types the caller knows and the result type the context may name, which
    /// instance's head unifies with them?" It replaces the earlier sequence of
    /// key GUESSES (solve the variable from the selector, else take the bare
    /// head, else fail) — a sequence that answered `Integer` for
    /// `fromInteger :: Integer -> a`, whose parameter does not mention the class
    /// variable at all.
    ///
    /// `arg_tys` are the argument types the caller knows, positionally; a
    /// shorter slice leaves the remaining parameters unconstrained.
    /// `result_ty` is the enclosing position's expectation, when it is concrete.
    ///
    /// A fresh variable is taken for each instance-head argument and for the
    /// class variable, so candidates cannot contaminate each other.
    pub fn select_instance(
        &self,
        class: &str,
        sig: &crate::ast::TypeExpr,
        class_var: &str,
        arg_tys: &[ValueTy],
        result_ty: Option<&ValueTy>,
        from: ModuleId,
        mut fresh: impl FnMut() -> ValueTy,
    ) -> Selected {
        let by_ty = self.instances_of(class, from);
        if by_ty.is_empty() {
            return Selected::Deferred;
        }
        let mut matches: Vec<(String, crate::types::infer::ClassVarSubst)> = Vec::new();
        for (key, instance) in &by_ty {
            // The class variable's own fresh id: the signature is instantiated
            // at the CANDIDATE's head, so `a` names this instance's type
            // argument and nothing else.
            let cv = match fresh() {
                ValueTy::Var(id) => id,
                other => unreachable!("`fresh` must yield a variable, got {other:?}"),
            };
            let head_ty = self.instance_head_vty(from, instance, &mut fresh);
            let subst = crate::types::infer::ClassVarSubst::Ty(head_ty.clone());
            let (params, ret) = crate::types::infer::signature_param_and_result_tys_conv(
                self,
                // The reader's module: the signature text is being instantiated
                // AT this call, and every name in it resolves where the call is
                // made — the same scope `instances_of(class, from)` selects in.
                from, class_var, &subst, sig, &mut fresh,
            );
            let mut unify = crate::types::Subst::default();
            let mut ok = true;
            // Only the positions the caller supplied are constrained: a missing
            // argument says NOTHING, which is what keeps a partial call from
            // narrowing the choice.
            for (want, got) in arg_tys.iter().zip(params.iter()) {
                if unify_value(
                    self,
                    &normalize_ctor_app(got),
                    &normalize_ctor_app(want),
                    &mut unify,
                    Span::new(0, 0),
                )
                .is_err()
                {
                    ok = false;
                    break;
                }
            }
            if ok {
                if let Some(want) = result_ty {
                    let got = ret.clone().unwrap_or(ValueTy::Var(cv));
                    if unify_value(
                        self,
                        &normalize_ctor_app(&got),
                        &normalize_ctor_app(want),
                        &mut unify,
                        Span::new(0, 0),
                    )
                    .is_err()
                    {
                        ok = false;
                    }
                }
            }
            if ok {
                matches.push((key.clone(), subst));
            }
        }
        // "Every instance fits" is not ambiguous — it is UNINFORMED. Nothing the
        // caller supplied discriminated, which is exactly the `Deferred` case
        // (`fromInteger :: Integer -> a` with no expected result fits all six
        // `Num` instances). Ambiguity is real only when the known types narrowed
        // the field but left more than one.
        let total = by_ty.len();
        match matches.len() {
            0 => Selected::Deferred,
            1 => {
                let (key, subst) = matches.pop().expect("one match");
                Selected::One { key, subst }
            }
            n if n == total => Selected::Deferred,
            _ => Selected::Ambiguous {
                keys: matches.into_iter().map(|(k, _)| k).collect(),
            },
        }
    }

    /// The candidate instance's head as a value type, with a FRESH variable for
    /// every type-constructor argument the head binds (`Kleisli m` → `m` fresh,
    /// `Tuple2 Int Int` → both concrete).
    ///
    /// A head is a `TName` (`Double`) or one `TApp` deep (`Kleisli m`,
    /// `Tuple2 Int Int`); a nested argument that is itself a type variable is
    /// resolved through `bound`, and any other argument goes through
    /// [`Self::vty_of_name`].
    fn instance_head_vty(
        &self,
        from: ModuleId,
        instance: &InstanceInfo,
        fresh: &mut impl FnMut() -> ValueTy,
    ) -> ValueTy {
        let mut bound: std::collections::HashMap<&str, ValueTy> = Default::default();
        for name in &instance.head_args {
            bound.insert(name.as_str(), fresh());
        }
        let arg_vty = |te: &crate::ast::TypeExpr,
                       bound: &std::collections::HashMap<&str, ValueTy>|
         -> Option<ValueTy> {
            match te {
                crate::ast::TypeExpr::TName(n) => bound
                    .get(n.as_str())
                    .cloned()
                    .or_else(|| self.vty_of_name_in(n, from)),
                _ => None,
            }
        };
        match &instance.head {
            // A BARE constructor head (`instance Monoid List`) means "for every
            // `List a`": its KIND says so (`List :: * -> *`), which is the one
            // distinction needed — `Double :: *` is not quantified, `List` is.
            // Give each parameter a fresh variable.
            crate::ast::TypeExpr::TName(n) => match self.type_ctor_arity(n) {
                Some(k) if k > 0 => {
                    let args: Vec<ValueTy> = (0..k).map(|_| fresh()).collect();
                    self.ctor_application_in(n, args, from)
                }
                _ => self.vty_of_name_in(n, from).unwrap_or_else(|| {
                    ValueTy::Con(self.intern(n), self.tycon_owner_in(n, from), vec![])
                }),
            },
            crate::ast::TypeExpr::TApp(head, args) => {
                let resolved: Vec<ValueTy> =
                    args.iter().filter_map(|a| arg_vty(a, &bound)).collect();
                self.ctor_application_in(head, resolved, from)
            }
            _ => ValueTy::Con(
                self.intern(&instance.ty),
                self.tycon_owner_in(&instance.ty, from),
                vec![],
            ),
        }
    }

    pub(crate) fn class_var_solved_ty(
        &self,
        from: ModuleId,
        sig: &crate::ast::TypeExpr,
        class_var: &str,
        selector_ty: &ValueTy,
        class_var_var: TypeVarId,
        fresh: impl FnMut() -> ValueTy,
    ) -> Option<ValueTy> {
        let idx = class_var_param_pattern(sig, class_var)?;
        let sig = match sig {
            crate::ast::TypeExpr::TConstrained(_, inner)
            | crate::ast::TypeExpr::TForall(_, inner) => inner.as_ref(),
            other => other,
        };
        let arg = match sig {
            crate::ast::TypeExpr::TFunc(args, _) => args.get(idx)?,
            _ => return None,
        };
        let pattern = crate::types::infer::class_var_pattern_vty(
            self,
            from,
            class_var,
            class_var_var,
            arg,
            fresh,
        );
        let mut subst = Subst::default();
        // The value side spells a concrete constructor application `App`
        // (builtin ctor) or `Data`/`Newtype` (declared shape), while an instance
        // head's pattern is always an application: an `App`-vs-`Data` pair with
        // the same head is the same type to the registry, but the unifier
        // compares variants strictly. Normalize both sides before unifying.
        unify_value(
            self,
            &normalize_ctor_app(&pattern),
            &normalize_ctor_app(selector_ty),
            &mut subst,
            Span::new(0, 0),
        )
        .ok()?;
        let solved = subst.resolve_value(&ValueTy::Var(class_var_var));
        // Still an unresolved variable: no concrete class variable.
        match solved {
            ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..) => None,
            other => Some(other),
        }
    }

    /// Register a derived (structural) `Eq`/`Ord` instance for every type the
    /// language can COMPARE structurally:
    ///
    /// * every registered SCALAR leaf (`Int`, `Double`, `String`, `Buffer`,
    ///   `()`), from [`Self::scalars`] — the one registry — not from a private
    ///   list here;
    /// * every DECLARED data type whose shape is a [`DataInfo::Record`] or a
    ///   [`DataInfo::Sum`] — the two shapes that have fields/payloads to
    ///   compare. A [`DataInfo::Opaque`] declaration (`World`, `STState`,
    ///   `STRef`, the io-stream handles) names a HANDLE with nothing to
    ///   inspect, so no instance is derived — GHC likewise has no `Eq`/`Ord`
    ///   for such a type;
    /// * the builtin container constructors ([`Self::ctor_kinds`] —
    ///   `List`/`Set`/`Map`/`Array`/`Tuple2`/`Either`/`Maybe`), whose structural
    ///   order the interpreter's `value_cmp` implements — unless the name is an
    ///   OPAQUE declaration (`STArray`);
    /// * every newtype (derived by its inner, spec §2.5; `value_cmp` unwraps
    ///   it).
    ///
    /// `Thunk` values get no instance. Every entry is inserted only when the
    /// name has none, so an EXPLICIT `instance Eq T`/`instance Ord T` always
    /// wins. Derived instances are markers: their method bodies are not run —
    /// the interpreter's `value_cmp` implements the order.
    /// Whether a declared type's values admit a STRUCTURAL comparison.
    ///
    /// A sum is comparable when every payload is; a record when every field is.
    /// A field of function type is not: functions have no defined equality, and
    /// a declaration that carries one is a handle (`ST`, `IO`,
    /// `Kleisli`), not an ordinary value. Deriving `Eq`/`Ord` for such a type
    /// would promise a comparison the runtime cannot honour.
    fn is_comparable_declaration(&self, info: &DataInfo) -> bool {
        // An OPAQUE type is a handle (`World`, `STRef s a`): deriving `Eq`/`Ord`
        // for it would promise a comparison the runtime cannot honour. It has no
        // constructors, so a field walk alone would vacuously answer "yes".
        if matches!(info, DataInfo::Opaque) {
            return false;
        }
        // Otherwise one walk over every constructor's every field: a product and
        // a sum differ only in how many constructors they have.
        info.constructors()
            .iter()
            .all(|c| c.fields.iter().all(|f| is_comparable_vty(&f.ty)))
    }

    /// Give every COMPARABLE declared type a structural `Eq`/`Ord` marker.
    ///
    /// Called once after the prelude and the program's declarations are
    /// registered. A type that cannot be compared (an opaque handle, or a
    /// declaration carrying a function field) is skipped rather than given an
    /// instance the runtime could not honour.
    /// Derive the `Eq`/`Ord` instances a COMPILATION is entitled to.
    ///
    /// This is an explicit STAGE, and it has exactly three sources, each with
    /// the module that owns the resulting instance:
    ///
    /// 1. **The compiler's own vocabulary** — the scalars (`Double`, `Int`, …)
    ///    and the builtin containers (`List`, `Maybe`, `Array`, …). These are
    ///    library types the compiler supplies, and GHC's own `Prelude`/`base`
    ///    declare the corresponding instances, so rill gives them theirs
    ///    unconditionally. Owner: the module that DECLARES the type.
    /// 2. **The Prelude's `deriving` clauses** — `data Bool = False | True`
    ///    followed by `deriving (Eq, Ord)` in `PRELUDE`. Owner: `prelude`.
    /// 3. **A user `deriving` clause** — Haskell 2010 §4.3.3. WITHOUT one, a
    ///    declared type gets NO derived instance, which is what GHC 9.10.3
    ///    reports: `data P = P Double` with `P 1.0 == P 2.0` is
    ///    `No instance for (Eq P)`.
    ///
    /// A type that cannot be compared (an opaque handle, or a declaration
    /// carrying a function field) is skipped even when asked: GHC rejects
    /// `deriving Ord` for a function-valued field rather than promising a
    /// comparison the runtime could not honour.
    ///
    /// IDEMPOTENT: a pair that already has its marker in its owner's table is
    /// left alone, because this runs once per compiled module and once per
    /// test that asks.
    pub fn derive_eq_ord(&mut self) {
        // (name, owner). The owner is what makes the instance VISIBLE to a
        // reader whose import chain reaches that module (§5.5.2).
        let mut asked: Vec<(String, ModuleId)> = Vec::new();

        // THE ONLY ROUTE IS A `deriving` CLAUSE (Haskell 2010 §4.3.3).
        //
        // "data and newtype declarations contain an optional deriving form. If
        // the form is included, then derived instance declarations are
        // automatically generated for the datatype in each of the named
        // classes." There is no sweep over the registry, and no `Eq` for a type
        // that never asked: GHC 9.10.3 measures `data P = P Double` without
        // `deriving` as `No instance for (Eq P)`.
        //
        // The types that DO have instances without writing `deriving` are the
        // ones whose instance is WRITTEN: the simple lifted types (`Int`,
        // `Double`, `Char`, `Integer`, `Ratio a`, `FixedBuffer a`) state theirs
        // in `PRELUDE_EQ_ORD` beside the class, and every declared type states a
        // clause at its own declaration.
        for (name, class, owner) in self.deriving_clauses() {
            // A `data` type's comparability is its FIELDS; a NEWTYPE's is its
            // single field's. Both are the same judgement about comparable
            // contents, and GHC refuses a derivation it could not honour
            // (a function-valued field is not comparable).
            let comparable = match self.data_of_owned(&name, owner) {
                Some(data) => self.is_comparable_declaration(data),
                // A newtype carries `NewtypeInfo`, not `DataInfo`; its field
                // type is already validated where the wrapper registers.
                None => self.newtype_info(&name).is_some(),
            };
            // `deriving Show` needs no comparability: a function-valued field
            // breaks `Eq`/`Ord` but not `Show`.
            if !comparable && class != "Show" {
                continue;
            }
            asked.push((name, owner));
            let _ = class;
        }

        // The classes a derived instance may be for come from the clauses, so a
        // user `deriving Show` does not silently gain `Ord`.
        for (name, owner) in asked {
            for class in self.derivable_classes_for(&name, owner) {
                // THE GENERATOR KNOWS THE CLASS, so it supplies the class's home
                // as well. §5.5.3 (Closure): entities the compiler needs for type
                // checking need not be imported, and the generated body names the
                // class's methods — so their scope is the class's module, named
                // HERE, by the code that asked for the instance. No lookup scans
                // for it afterwards.
                let Some(class_owner) = self.class_owner_of(&class).map(|(_, m)| m) else {
                    continue;
                };
                self.insert_derived(&name, owner, &class, class_owner);
            }
        }
    }

    /// Every `deriving` clause in the registry: `(type, class, owner module)`.
    ///
    /// The clause is read from the DECLARATION, so a type derived in one module
    /// cannot pick up a class another module asked for.
    fn deriving_clauses(&self) -> Vec<(String, String, ModuleId)> {
        let mut out = Vec::new();
        for (owner, bodies) in self.module_bodies_for_deriving() {
            for decl in bodies {
                // `data` and `newtype` both carry a clause (Haskell 2010 §4.3.3).
                let (name, deriving) = match decl {
                    Decl::Data { name, deriving, .. } => (name, deriving),
                    Decl::Newtype { name, deriving, .. } => (name, deriving),
                    _ => continue,
                };
                for class in deriving {
                    out.push((name.clone(), class.clone(), owner));
                }
            }
        }
        out
    }

    /// The classes a derived instance is allowed for `name` in `owner`.
    ///
    /// A type gets `Eq`/`Ord` when it ASKS for them — by being compiler-supplied
    /// (source 1) or by naming them in a `deriving` clause. Nothing else.
    fn derivable_classes_for(&self, name: &str, owner: ModuleId) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        // A DECLARED TYPE'S CLASSES ARE THE ONES ITS CLAUSE NAMES, and nothing
        // else (Haskell 2010 §4.3.3). `compiler_supplied` used to add `Eq`/`Ord`
        // to every type a compiler module declares, which is the sweep this
        // function was the last half of.
        for (tname, class, towner) in self.deriving_clauses() {
            if tname == name && towner == owner && !out.contains(&class) {
                out.push(class);
            }
        }
        out
    }

    /// Record one derived instance in its OWNER's table.
    ///
    /// The head is the SATURATED form GHC derives. Measured with
    /// `ghc -ddump-deriv` on `data Opt a = Some a | None deriving (Eq)`:
    ///
    /// ```text
    /// Derived class instances:
    ///   instance Eq a => Eq (Opt a) where
    /// ```
    ///
    /// So the head is `Opt a`, never the bare constructor `Opt` — a bare `Opt`
    /// has kind `* -> *`, and a class whose variable is a type (`Eq`, `Ord`)
    /// binds a type of kind `*` (§4.3.2 requires the two kinds to agree). The
    /// bare spelling made the derived instance fail its own kind check.
    fn insert_derived(&mut self, name: &str, owner: ModuleId, class: &str, class_owner: ModuleId) {
        let arity = self.type_ctor_arity_in(name, owner).unwrap_or(0);
        // The class variable's own parameters are fresh type variables in
        // declaration order (`Opt a`, `Opt a b`).
        //
        // They must be DISTINCT — §4.3.2 rejects a head whose variables repeat —
        // and the tuple family reaches arity 64, so a single letter is not
        // enough. The old `b'a' + (k % 26)` wrapped at 26 and produced
        // `Tuple27 a b … z a`, which the head check then refused. The suffix
        // style is GHC's own: `a`, `b`, …, `z`, `a1`, `b1`, …. A lowercase name
        // is what makes it a type VARIABLE (`type_entry`), which is the property
        // the head rule reads.
        let params: Vec<String> = (0..arity)
            .map(|k| {
                let letter = (b'a' + (k % 26) as u8) as char;
                let round = k / 26;
                if round == 0 {
                    letter.to_string()
                } else {
                    format!("{letter}{round}")
                }
            })
            .collect();
        let head = if params.is_empty() {
            crate::ast::TypeExpr::TName(name.to_string())
        } else {
            crate::ast::TypeExpr::TApp(
                name.to_string(),
                params
                    .iter()
                    .cloned()
                    .map(crate::ast::TypeExpr::TName)
                    .collect(),
            )
        };
        // The KEY is the constructor's name, not the saturated spelling. It is a
        // DISPATCH key, and this instance is a PARTIAL head in exactly the sense
        // [`InstanceInfo::ty`] documents ("a partial head keys by its
        // constructor"): a selector's concrete type is `Opt Double`, which
        // misses any saturated key but reaches this one through
        // `instance_exists`'s head-name fallback. The HEAD is the saturated
        // form, because that is the type the class variable binds and the form
        // `check_instance_head` must judge.
        let key = name.to_string();
        // §4.3.2: an instance is GLOBAL — selection is not a visibility
        // question, so EXISTENCE is not one either. `instance_sources` walks
        // the import graph from `owner`, and a HAND-WRITTEN instance lives
        // where its author put it: `instance Eq Int` is in `Prelude`, while
        // `data Int` is in `RLC.base`, which imports nothing upward. Scoped to
        // `owner` this check answered "no instance yet", so the generator
        // planted a SECOND `Eq Int` in `RLC.base` — a marker with EMPTY bodies,
        // because `Int`'s only field is the unlifted `Int#`. MEASURED: after
        // `derive_eq_ord` the whole registry held 406 instances, and `Eq Int`
        // resolved to `RLC.base` (bodylen 0) instead of `Prelude` (558) —
        // every comparison of two `Int`s then had no body to run.
        let already = self.instance_anywhere(class, &key).is_some()
            || self
                .instance_sources(class, &key, owner)
                .iter()
                .any(|(_, info)| info.ty == key);
        if already {
            return;
        }
        // Compose the bodies BEFORE the mutable borrow of `symbols` below.
        // THE BODY BELONGS TO THE MODULE THE INSTANCE LIVES IN.
        //
        // Haskell 2010 §4.3.3 requires only that a derived instance EXISTS for
        // the datatype; §5.4 then makes every instance visible along the import
        // chain, without the reader naming it. There is nothing to place: the
        // instance is part of the module that declares the type, exactly as the
        // comment on [`Self::derive_eq_ord`] states.
        //
        // A generated body names the class's METHODS (`==`, `compare`), and
        // §5.5.3 (Closure) is explicit that the compiler supplies what it needs
        // for type checking even when the source never mentions it. So the
        // method is resolvable HERE — by the class the generator was asked for,
        // not by a scan that finds some module somewhere declaring that name.
        // THE MODULE HOLDING THE INSTANCE RESOLVES THE BODY'S NAMES.
        //
        // §4.3.3 generates the instance FOR the datatype, so it lives with the
        // module that declares that datatype. Its body names the class's
        // methods, and those are declared elsewhere — `Eq` in `prelude` while
        // `data [] a` is in `RLC.base`. §5.7 permits mutually recursive modules,
        // so the honest fix is an ordinary IMPORT EDGE: the module that holds
        // the instance imports the one that declares the class. A loop in the
        // graph is legal (§5: "Modules may be mutually recursive").
        // NO IMPORT EDGE IS ADDED. §5.5.3 (Closure) makes the compiler supply
        // what it needs for type checking without the program naming it, and the
        // generated body is adopted by the CLASS's module — so the names it uses
        // are in scope where it lives. Adding an edge here would edit the
        // module graph, which is the one place §5.3 says an `import` decides.
        // THE BODY COMES FROM THE DECLARATION'S SHAPE (§4.3.3).
        //
        // `Eq`/`Ord` compare or order the fields; `Show` RENDERS them. Both are
        // the same judgement — "delegate each component to its own method" —
        // over different method bodies, so one entry point serves both:
        // `derived_bodies` for the comparing classes, `tuple_show_body` for the
        // tuple family's `Show` (which the generic template does not render).
        let methods = if class == "Show" && is_tuple_type(name) {
            let arity = self.type_ctor_arity_in(name, owner).unwrap_or(0);
            crate::types::ty::parse_generated_body(&tuple_show_body(arity), class_owner, "show")
                .map(|m| std::iter::once(m).collect::<HashMap<_, _>>())
                .unwrap_or_default()
        } else {
            self.derived_bodies(name, owner, class, class_owner)
        };
        // §4.3.3: a DERIVED instance carries one constraint per type parameter.
        //
        //     data Maybe a = Nothing | Just a    deriving (Eq)
        //     instance Eq a => Eq (Maybe a)
        //
        // The generated body delegates each field to the field type's own method
        // (`a == b`), so the parameters it mentions MUST be constrained — it is
        // what GHC derives, and what `derived_bodies` already writes into its
        // template text. `derived_context` is the same list in registry form.
        //
        // This used to be `vec![]` with the comment "derived marker — no
        // constraint list", which described a KERNEL-backed derivation (no
        // evidence needed) and became false when every derived body turned into
        // real source. MEASURED, and the reason no dictionary existed for an
        // inner list: `Eq []` was registered with an EMPTY context, so the
        // dictionary planner could not derive `Eq [Double]` from
        // `Eq [[Double]]` — GHC's own `$fEqList ($fEqList $fEqInteger)` is
        // exactly that step — and `[[1,2]] == [[9,9]]` compared inner lists as
        // bare element values.
        //
        // The tuple family is excluded: it registers through
        // `insert_tuple_instance`, which builds its template WITH a context.
        let derived_context: Vec<(String, String)> = params
            .iter()
            .map(|p| (class.to_string(), p.clone()))
            .collect();
        self.symbols
            .entry(owner)
            .or_default()
            .instances
            .entry(class.to_string())
            .or_default()
            .entry(key.clone())
            .or_insert_with(|| InstanceInfo {
                class: class.to_string(),
                head,
                ty: key,
                constraints: derived_context,
                head_args: params, // the quantified parameters
                head_quantified: arity > 0,
                // NO LONGER AN EMPTY MARKER. A derived instance used to carry
                // `methods: {}` and rely on a structural kernel at run time.
                // With the kernel layer gone, a marker is a dictionary with no
                // body, which lowering reports as "no instance … and no default".
                //
                // The bodies are GENERATED from the declaration's shape, which
                // is what GHC's `deriving` produces: for `Eq`, compare the
                // constructor tags and then every field with the FIELD's own
                // `==`; for `Ord`, the same order with `compare` on the fields.
                // Delegating rather than "structural" is load-bearing: measured
                // on GHC 9.10.3, `[nan] == [nan]` is `False` because the
                // CONTAINER calls the ELEMENT's `==`, while a structural walk
                // over the arena would answer `True`.
                methods,
                primitive: false,
                from_prelude: true,
                owner,
            });
    }

    /// The `deriving` bodies for `class` over the type `name`: `(method, body)`.
    ///
    /// Generated from the declaration's SHAPE, and DELEGATING to each field's
    /// own instance — which is what GHC's `deriving` means. A structural walk
    /// over the runtime representation would be a different semantics: measured
    /// on GHC 9.10.3, `[nan] == [nan]` is `False` (`NaN /= NaN` through the
    /// element's `Eq`) while any shape-based comparison answers `True`.
    ///
    /// `None` when the type has no inspectable constructors (an opaque handle),
    /// so a caller keeps the old marker rather than inventing a body.
    fn derived_bodies(
        &self,
        name: &str,
        owner: ModuleId,
        class: &str,
        class_owner: ModuleId,
    ) -> HashMap<String, (Vec<String>, crate::ast::Expr)> {
        if !matches!(class, "Eq" | "Ord" | "Show") {
            return HashMap::new();
        }
        let Some(info) = self.data_of_owned(name, owner) else {
            return HashMap::new();
        };
        if matches!(info, DataInfo::Opaque) || info.constructors().is_empty() {
            return HashMap::new();
        }
        let src = if class == "Show" {
            generated_show_body(info)
        } else {
            generated_eq_ord_body(name, class, info)
        };
        // THE HEAD AND THE CONTEXT are the type's OWN parameters.
        //
        // Haskell 2010 §4.3.3 derives the instance for a PARAMETRISED type with
        // the parameters as instance variables:
        //
        //     data Maybe a = Nothing | Just a  deriving (Eq)
        //     instance Eq a => Eq (Maybe a)
        //
        // The generated body DELEGATES each field to the field type's own
        // method (`a == b`), so the parameters the body mentions must be
        // constrained — exactly the context GHC derives. Emitting a bare
        // `instance Eq Maybe` (an unsaturated head) is not the same instance:
        // it asserts a dictionary for the CONSTRUCTOR, which no selector-driven
        // dispatch ever asks for.
        let params: Vec<String> = (1..=self.type_ctor_arity_in(name, owner).unwrap_or(0))
            .map(placeholder_name)
            .collect();
        let head = if params.is_empty() {
            name.to_string()
        } else {
            format!("({name} {})", params.join(" "))
        };
        // ONE CONSTRAINT PER PARAMETER, all sharing the class:
        //
        //     instance (Eq a, Eq b) => Eq (Either a b)
        //
        // `format!("{class} {}", params.join(", "))` wrote `Eq a, b =>`, which
        // binds `Eq` to `a` only and leaves `b` uncon­strained — and the parser
        // then either rejected it or produced an instance whose context did not
        // mention every variable. MEASURED: `Eq Either` (arity 2) had NO
        // methods while `Eq Maybe` (arity 1) had them, which is exactly this
        // difference.
        let context = if params.is_empty() {
            String::new()
        } else if params.len() == 1 {
            format!("{class} {} => ", params[0])
        } else {
            let each: Vec<String> = params.iter().map(|p| format!("{class} {p}")).collect();
            format!("({}) => ", each.join(", "))
        };
        let text = format!("instance {context}{class} {head} where {{ {src} }}; main = ();");
        // ADOPT THE GENERATED TEXT WITH THE CLASS's MODULE.
        //
        // What this text NAMES is the class's own vocabulary (`==`, `compare`),
        // not the type's constructors; §5.5.2 resolves a reference in the module
        // whose text wrote it, and this text is generated to denote the class's
        // methods. MEASURED: the body was adopted with the TYPE's module, and
        // `data []` lives in `RLC.base` while `Eq` lives in `prelude` — a module
        // `RLC.base` does not import — so `==` resolved nowhere and a lambda
        // inside the generated body captured it as a free variable
        // (`[[1.0]] == [[1.0]]` was "unknown `==` in value lowering").
        // THE TEXT IS THE CLASS's (§5.5.2).
        //
        // What this generated body NAMES is the class's own vocabulary (`==`,
        // `compare`, `show`), not the type's constructors. A reference resolves
        // in the module whose TEXT wrote it, and the text that means "the
        // class's `==`" is the class's. Adopting it with the TYPE's module
        // (`RLC.base`, which declares `data Tuple2`) left `==` unresolved —
        // that module need not see the class at all — and the workaround added
        // an import edge from there, which turned an ordinary graph into a CYCLE
        // (`RLC.base → RLC.Classes → RLC.base`) and made the module ORDER
        // depend on which edge was walked first.
        //
        // §5.0 makes mutual recursion between modules legal, so the cycle alone
        // would be fine; what was illegal is that the fix required it. A body
        // adopted by the module that wrote the text needs no edge.
        cached_generated_instance(text, class_owner).unwrap_or_default()
    }

    /// The `(module, bodies)` pairs a `deriving` clause may be read from.
    ///
    /// The Prelude's own text first (it is the one library whose clauses the
    /// compiler carries), then every module's recorded declarations. There is
    /// no flat DEFINITION table: a clause is read from the module that wrote it.
    fn module_bodies_for_deriving(&self) -> Vec<(ModuleId, Vec<Decl>)> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| {
                let bodies = self
                    .modules
                    .get(&id)
                    .map(|m| m.bodies.clone())
                    .unwrap_or_default();
                (id, bodies)
            })
            .filter(|(_, b)| !b.is_empty())
            .collect()
    }

    /// The registry entry for a type-level NAME — the single answer to "what
    /// does this name denote".
    ///
    /// Resolution order (Haskell 2010 §3.1 lexical rules come first):
    ///
    /// 1. a registered predefined scalar (`Int`, `Double`, `Bool`, `String`,
    ///    `Buffer`, `()`);
    /// 2. a `type` synonym, deferred to its final target;
    /// 3. a `newtype` wrapper;
    /// 4. a declared `data`/abstract type or a builtin constructor, with its
    ///    type-argument arity;
    /// 5. any other LOWERCASE name — a type VARIABLE (it is not a type, but it
    ///    is a well-formed name in the type language);
    /// 6. otherwise `None`: an UPPERCASE name that no declaration introduced
    ///    does not exist (`unknown type name`).
    ///
    /// A synonym entry names the target it ENDS at: a chain of bare names is
    /// followed ([`Self::alias_final_expr`]), and a parameterized target keeps
    /// its source spelling (`type IntBox = Box Int` → `Alias("Box Int")`).
    /// The VALUE type it denotes is [`Self::vty_of_name`]'s answer, which
    /// expands the expression.
    /// Begin registering a new module.
    ///
    /// Every declaration registered after this call records this module as its
    /// origin, which is what distinguishes "declared twice here" (an error) from
    /// "declared once here, once in an imported module" (ambiguity).
    pub fn begin_module(&mut self) -> ModuleId {
        self.begin_named_module("<anonymous>")
    }

    /// Begin a module that has a NAME, which is what a diagnostic reports.
    ///
    /// The name is only a label: no resolver branches on it. `prelude` and a
    /// user module go through this same call, which is what makes "the Prelude
    /// is just another module" mechanical rather than a convention.
    pub fn begin_named_module(&mut self, name: &str) -> ModuleId {
        // An ID ALLOCATOR, not a "current module": the id it returns is the
        // caller's to hold in its own frame. Nothing here says which module is
        // being compiled — that is always a parameter.
        // A MODULE NAME IDENTIFIES A MODULE. Two modules with one name make
        // `<module>.<name>` ambiguous (measured: `TyCtxt::compile_module` named
        // every module `<module>`, so two of them produced the SAME qualified
        // name). A qualified name is the entity identity (Haskell 2010 §5.5.2),
        // so the registry must not hand out two modules under one name.
        //
        // The placeholder names are the exception: they are diagnostics for an
        // anonymous unit, never an identity. They are suffixed so they stay
        // distinct without becoming meaningful.
        let mut name = name.to_string();
        if name.starts_with('<') && self.module_names.values().any(|n| *n == name) {
            let mut n = 2usize;
            loop {
                let candidate = format!("{name}#{n}");
                if !self.module_names.values().any(|v| *v == candidate) {
                    name = candidate;
                    break;
                }
                n += 1;
            }
        }
        self.next_module = self.next_module.wrapping_add(1);
        let id = self.next_module;
        self.module_names.insert(id, name.clone());
        self.modules.insert(
            id,
            ModuleInfo {
                name,
                imports: Vec::new(),
                exports: None,
                export_members: Vec::new(),
                import_specs: HashMap::new(),
                bodies: Vec::new(),
                value_tys: std::collections::HashMap::new(),
                literal_tys: std::collections::HashMap::new(),
                values: HashMap::new(),
                reduced: HashMap::new(),
            },
        );
        self.symbols.insert(id, ModuleSymbols::default());
        // A MODULE SEES THE PRELUDE, and only the Prelude, without writing an
        // `import` — Haskell 2010 §5.6.1: "The Prelude module is imported
        // automatically into all modules as if by the statement `import
        // Prelude`". ONE module, because that is the only one the report names.
        //
        // It used to receive EVERY compiler-owned module (`Compiler`,
        // `primitives`, `prelude`, `lazy-prelude`, `Rill`) as a DIRECT
        // import. That made the graph one step deep by construction, so no
        // resolution rule could keep `Compiler` out of a program's scope: §5.3.2
        // extends the environment with what a direct import EXPORTS, and
        // `Compiler` was a direct import of every module.
        //
        // The rest of the chain is the dependency graph the modules themselves
        // declare: `prelude` imports `primitives`, which imports `Compiler`. A
        // name crosses a boundary only where the importing module genuinely
        // imports the module that exports it.
        //
        // NEVER ITSELF: `Compiler` is created first and imports nothing.
        // `prelude` is §5.6.1's automatic import; `primitives` carries the LIFTED
        // language types (§6.1) and is imported by everything for the same
        // reason — a module that could not name `Int` would not be a Haskell
        // module. NOTE the deliberate absence of `Compiler`: the REPRESENTATION
        // is imported only by the compiler's own modules, which state it in
        // `builtin_dependencies`.
        // The single implicit-`Prelude` point (§5.6.1): every module receives
        // `import Prelude` unless the registry entry for that module says
        // otherwise (the compiler's own layers below the Prelude).
        let implicit_prelude = self
            .builtin_modules
            .iter()
            .find(|m| m.name == self.module_name(id))
            .map(|m| m.implicit_prelude)
            .unwrap_or(true);
        if implicit_prelude {
            if let Some(prelude_id) = self.module_named("Prelude") {
                let still_named = self.module_name(id) != "Prelude";
                if still_named {
                    self.add_import(id, prelude_id);
                }
            }
        }
        // EVERY module exports what it DECLARES, so state that now — after the
        // imports exist, which a surface list needs (§5.2 lets an entry be an
        // imported entity). A module whose declarations arrive LATER (the
        // compiler's own `Compiler` module, assembled after this call) states its
        // surface again when it is filled.
        let declared: Vec<String> = self
            .symbols
            .get(&id)
            .map(|syms| syms.declared.keys().map(|(n, _)| n.clone()).collect())
            .unwrap_or_default();
        if let Some(info) = self.modules.get_mut(&id) {
            if info.exports.is_none() && !declared.is_empty() {
                let mut listed = declared;
                listed.sort();
                listed.dedup();
                info.exports = Some(listed);
            }
        }
        id
    }

    /// Begin a module and record the imports the CALLER decided it has.
    ///
    /// A module's imports are the modules it depends on — never itself, and
    /// never guessed. Measured with the old auto-fill: `prelude` imported
    /// `[1, 2]` and `Rill` imported `[1, 2, 3]`, i.e. each listed
    /// ITSELF, because the module was already registered when the list was
    /// scanned.
    pub fn begin_module_with_imports(&mut self, name: &str, dependencies: &[ModuleId]) -> ModuleId {
        let id = self.begin_named_module(name);
        for d in dependencies {
            self.add_import(id, *d);
        }
        id
    }

    /// Compile every compiler-supplied TEXT module in dependency order.
    ///
    /// The dependency graph is read from each module's own `import`
    /// declarations (§5.3); the order is the strongly-connected-component
    /// condensation, so modules may import each other (§5.7). Frames for one
    /// component are created before any of its declarations are registered, so
    /// mutual imports resolve.
    pub fn compile_builtin_text_modules(
        &mut self,
        mode: crate::mode::Mode,
    ) -> Result<(), CompileError> {
        let registry = self.builtin_modules.clone();
        let text_modules: Vec<&crate::types::registry::BuiltinModule> = registry
            .iter()
            .filter(|m| matches!(m.source, crate::types::registry::BuiltinSource::Text(_)))
            .collect();
        // Graph edges: module name -> imported compiler module names, in
        // source order, deduplicated.
        let mut graph: HashMap<String, Vec<String>> = HashMap::new();
        let mut texts: HashMap<String, String> = HashMap::new();
        let known: HashSet<String> = registry.iter().map(|m| m.name.to_string()).collect();
        for m in &text_modules {
            let text = m.text().expect("text module has text");
            let mut imported: Vec<String> = parse_import_names(&text)
                .into_iter()
                .filter(|n| known.contains(n) && n != m.name)
                .collect();
            // The implicit-`Prelude` edge (§5.6.1) is part of the dependency
            // graph too, so SCC ordering places the Prelude first.
            if m.implicit_prelude && m.name != "Prelude" && !imported.iter().any(|n| n == "Prelude")
            {
                imported.push("Prelude".to_string());
            }
            graph.insert(m.name.to_string(), imported);
            texts.insert(m.name.to_string(), text);
        }
        let roots: Vec<String> = text_modules.iter().map(|m| m.name.to_string()).collect();
        let order = scc_dependency_order(&roots, &graph);
        // Group into SCCs (a singleton without a self-loop may run immediately).
        let mut placed: HashSet<String> = HashSet::new();
        for scc in order {
            // Frame every module of the component first, with imports to the
            // already-compiled dependencies. Imports inside the component are
            // added once all frames exist.
            let mut ids: Vec<(ModuleId, String)> = Vec::new();
            for name in &scc {
                if let Some(existing) = self.module_named(name) {
                    ids.push((existing, name.clone()));
                    continue;
                }
                let id = self.begin_named_module(name);
                self.imported_modules.insert(name.clone());
                for dep in graph.get(name).map(|v| v.as_slice()).unwrap_or(&[]) {
                    if let Some(dep_id) = self.module_named(dep) {
                        self.add_import(id, dep_id);
                    }
                }
                ids.push((id, name.clone()));
            }
            // Now that every frame in the component exists, add the edges of
            // the explicit imports (with their specs, §5.3.1) and the implicit
            // Prelude edge for modules that take one.
            for (id, name) in &ids {
                let text = texts.get(name).expect("module text");
                let specs = parse_embedded_imports(text);
                for (dep_name, spec) in &specs {
                    if let Some(dep_id) = self.module_named(dep_name) {
                        self.add_import(*id, dep_id);
                        if spec.is_some() {
                            self.set_import_spec(*id, dep_id, spec.clone());
                        }
                    }
                }
                let implicit = registry
                    .iter()
                    .find(|m| m.name == name)
                    .map(|m| m.implicit_prelude)
                    .unwrap_or(false);
                if implicit && name != "Prelude" {
                    if let Some(prelude_id) = self.module_named("Prelude") {
                        self.add_import(*id, prelude_id);
                    }
                }
            }
            for (id, name) in &ids {
                if placed.contains(name) {
                    continue;
                }
                placed.insert(name.clone());
                let text = texts.get(name).expect("module text");
                let decls = import_embedded_module(self, *id, name, text);
                if let Some(module) = self.modules.get_mut(id) {
                    module.bodies = decls;
                }
            }
        }
        Ok(())
    }

    /// Depth-first post-order over the dependency graph (used by queries that
    /// walk what a module imports).
    fn collect_dependency_order(
        &self,
        id: ModuleId,
        seen: &mut HashSet<ModuleId>,
        order: &mut Vec<ModuleId>,
    ) {
        if !seen.insert(id) {
            return;
        }
        for dep in self.imports_of(id).iter().copied() {
            self.collect_dependency_order(dep, seen, order);
        }
        order.push(id);
    }

    /// Whether a program may name `module` in an `import` declaration.
    pub fn is_importable_module(&self, module: &str) -> bool {
        if module.starts_with("RLC.") {
            return false;
        }
        self.builtin_modules
            .iter()
            .find(|m| m.name == module)
            .map(|m| m.importable)
            .unwrap_or(true)
    }

    /// The compiler-owned modules in SCC dependency order: a module follows
    /// what it imports. Mutually recursive modules appear together.
    pub fn compiler_module_order(&self) -> Vec<ModuleId> {
        let names: Vec<String> = self
            .builtin_modules
            .iter()
            .map(|m| m.name.to_string())
            .collect();
        let graph: HashMap<String, Vec<String>> = names
            .iter()
            .map(|name| {
                let deps = self
                    .module_named(name)
                    .map(|id| {
                        self.imports_of(id)
                            .iter()
                            .filter_map(|d| self.modules.get(d).map(|m| m.name.clone()))
                            .filter(|d| self.builtin_modules.iter().any(|b| b.name == d))
                            .collect()
                    })
                    .unwrap_or_default();
                (name.clone(), deps)
            })
            .collect();
        let order = scc_dependency_order(&names, &graph);
        order
            .into_iter()
            .flat_map(|scc| scc.into_iter())
            .filter_map(|n| self.module_named(&n))
            .collect()
    }

    /// The bodies of the COMPILER modules, in dependency order.
    pub fn compiler_module_bodies(&self) -> Vec<Decl> {
        let mut out = Vec::new();
        for id in self.compiler_module_order() {
            let Some(module) = self.modules.get(&id) else {
                continue;
            };
            for decl in &module.bodies {
                if matches!(
                    decl,
                    Decl::Eval { .. } | Decl::TypeAlias { .. } | Decl::Newtype { .. }
                ) && decl.name() != "main"
                {
                    out.push(decl.clone());
                }
            }
        }
        out
    }

    /// The DECLARATION a value name denotes, read from the module that OWNS it.
    ///
    /// The ONE name→body lookup. A value name is resolved through
    /// [`Self::resolve`] in [`NameSpace::Var`] — the same call types use, so
    /// §5.5.2's own-then-imports order and `Ambiguous occurrence` are decided in
    /// one place — and the declaration itself is then read out of `bodies` of
    /// the module that won.
    ///
    /// Two things this replaces, both of which answered only by accident:
    ///
    ///  * lowering's flat `HashMap<String, Decl>`, filled from
    ///    the module bodies in IMPORT-GRAPH order and read with
    ///    last-write-wins, so a shadow was decided by an id rather than by the
    ///    import chain;
    ///  * the separate `constrained_sig` / `foreign_sig` walks, each of which
    ///    re-implemented own-then-imports for one declaration kind.
    ///
    /// `None` for an unknown or AMBIGUOUS name: picking one of two is a guess,
    /// and GHC reports the use as ambiguous instead.
    /// The body a REFERENCE reaches for the declaration at `index` in
    /// `module`: the COMPILED form when the reducer produced one, else the
    /// source. The ONE body→reader path.
    ///
    /// The source stays intact in [`ModuleInfo::bodies`], so a diagnostic span
    /// always points at text the user wrote, and a body can never be reduced
    /// twice (the reducer inlines across calls, so re-reducing an already
    /// unfolded body duplicates code and loses argument positions).
    pub fn body_of(&self, module: ModuleId, index: usize) -> Option<&Decl> {
        let m = self.modules.get(&module)?;
        m.reduced.get(&index).or_else(|| m.bodies.get(index))
    }

    /// Whether `name` is a CLOSED definition (a CAF) as seen from `from` —
    /// zero λ-parameters, judged by the scheme of the module that DECLARES it.
    ///
    /// A PROJECTION of the scheme, never a name set. The former
    /// `TypedModule::cafs` was a flat `HashSet<String>` built from
    /// `{n | scheme.lam_count == 0}` over the whole visible environment, so one
    /// `String` key could not tell this module's `otherwise` from the Prelude's:
    /// measured, the set always held the Prelude's `otherwise` and
    /// `__prelude_end`, and a module that declared its own `otherwise` inherited
    /// the Prelude's closed-ness.
    ///
    /// The criterion is ONLY the λ-count. The old doc also named "zero signal
    /// input channels" — a concept this language no longer has (measured: no
    /// `in_channels`/`num_input` anywhere in `ty.rs`), left over from the
    /// deleted arrow language.
    pub fn is_caf(&self, name: &str, from: ModuleId) -> bool {
        match self.value_scheme(name, from) {
            Some(scheme) => scheme.lam_count == 0,
            _ => false,
        }
    }

    /// The RECORD for `name` as visible from `from` — the declaration that
    /// introduced it and the stage its type has reached.
    ///
    /// The ONE name→record path. It resolves through the same own-then-imports
    /// walk as every other query (§5.5.2), so a name this module never imported
    /// cannot answer, and a module's own declaration always wins.
    pub fn value_of(&self, name: &str, from: ModuleId) -> Option<&ValueDecl> {
        // BOTH spaces are asked: a caller asking "the record for `C`" means the
        // class, and one asking "the record for `show`" means the method the
        // class introduced. §1.4 keeps the spaces apart for RESOLUTION, which
        // `resolve` already does per space; a record lookup that named one space
        // would answer `None` for half the names a module declares.
        for space in [NameSpace::Var, NameSpace::TyCon] {
            if let Resolution::Declared(b) = self.resolve(name, space, from) {
                if let Some(rec) = self
                    .modules
                    .get(&b.module)
                    .and_then(|m| m.values.get(&(name.to_string(), space)))
                {
                    return Some(rec);
                }
            }
        }
        // A METHOD is not a declaration: it is a name the CLASS declaration
        // introduced. Measured, `class C a where { m :: … }` produces a
        // `Decl::Class` whose `methods` list names `m`, and NO declaration
        // named `m` exists (0 of the Prelude's 56 method names appear in
        // `bodies`). So the record it answers is its CLASS's — the declaration
        // that introduced it — which is exactly "a name is how another body
        // refers to one declaration".
        let class = self.class_of_method(name, from)?;
        let owner = match self.resolve(&class, NameSpace::TyCon, from) {
            Resolution::Declared(b) => b.module,
            _ => return None,
        };
        self.modules
            .get(&owner)?
            .values
            .get(&(class, NameSpace::TyCon))
    }

    /// THE SCHEME OF A VALUE NAME — one answer for every binding (§4.1.2).
    ///
    /// A name is either a DECLARATION (its record is in its owner's `values`)
    /// or a CLASS METHOD (the class declares it, §4.3.1, and `NameKind::Method`
    /// carries the scheme the class built for it). Asking the two questions in
    /// one place is what keeps a caller from having to know which kind it has.
    ///
    /// MEASURED before this: every `value_of(..).final_scheme()` answered `None`
    /// for `mappend`, `foldl`, `show` and `length`, because `value_of` answers a
    /// method with its CLASS's record — a type-space kind, which has no value
    /// scheme. Lowering compensated by branching on `class_of_method` in ten
    /// places, and a method used as a VALUE had no record to dispatch on.
    pub fn value_scheme(&self, name: &str, from: ModuleId) -> Option<&Scheme> {
        match self.resolve(name, NameSpace::Var, from) {
            Resolution::Declared(b) => match &b.kind {
                // A METHOD: its class declaration holds the scheme.
                NameKind::Method { scheme, .. } => Some(scheme),
                // An ordinary binding: its own declaration's record.
                _ => self
                    .modules
                    .get(&b.module)?
                    .values
                    .get(&(name.to_string(), NameSpace::Var))?
                    .final_scheme(),
            },
            // An AMBIGUOUS method still answers with its scheme, for the same
            // reason `class_of_method` answers with its class: the collision
            // belongs to the USE, not to "what does this name's type look like".
            Resolution::Ambiguous(routes) => routes.iter().find_map(|b| match &b.kind {
                NameKind::Method { scheme, .. } => Some(&**scheme),
                _ => None,
            }),
            _ => None,
        }
    }

    /// The `Decl::Builtin` a primitive `name` denotes FROM `from`, if the name
    /// is one.
    ///
    /// A primitive is a DECLARATION (`Compiler`'s), so asking for it goes
    /// through the ordinary §5.5.2 resolution rather than a name table in a
    /// lowering or inference pass. This is that question in ONE place, so the
    /// two passes cannot disagree about whether a name is a primitive.
    pub fn builtin_decl(&self, name: &str, from: ModuleId) -> Option<&Decl> {
        match self.value_decl(name, from) {
            Some((_, d @ Decl::Foreign { .. })) => Some(d),
            _ => None,
        }
    }

    pub fn value_decl(&self, name: &str, from: ModuleId) -> Option<(ModuleId, &Decl)> {
        let owner = match self.resolve(name, NameSpace::Var, from) {
            Resolution::Declared(b) => b.module,
            _ => return None,
        };
        let module = self.modules.get(&owner)?;
        // A VALUE binding only: `Decl::Eval` (a definition, with or without a
        // signature) or `Decl::Foreign` (whose body the compiler supplies). The
        // module's body list also holds `data`, `type`, `newtype`, `typeclass`
        // and `instance` declarations, and those have NO `body()` — returning one
        // from a name→body lookup made `Decl::body()`'s own `unreachable!` fire
        // (measured: "declaration variant has no body").
        //
        // The LAST match wins WITHIN one module: desugaring merges a `Signature`
        // + `Eval` pair into one `Eval`, so a module holds at most one.
        // THE COMPILED BODY WINS. A module holds the source in `bodies` and the
        // reducer's output in `reduced`, so a reader must reach the latter or it
        // would lower one body while the definition's own track used another —
        // measured, `f a b = a; g = f "X" "Y"` printed the SECOND argument
        // because this answered the pre-reduction `Apply(Apply(Ref f …))`.
        // A DECLARATION WITH A BODY is `Eval` (a definition), `Foreign` (a host
        // factory) or `Builtin` (a language primitive). A `Builtin` carries no
        // `Expr`: its implementation is the Rust operation in `op`, and its TYPE
        // is its declared `sig` — the same shape `Foreign` has. It must therefore
        // NOT go through `body_of`, which would answer a reduced body it does not
        // have.
        let index = module.bodies.iter().rposition(|d| {
            d.name() == name && matches!(d, Decl::Eval { .. } | Decl::Foreign { .. })
        })?;
        // A compiler primitive is a `Decl::Foreign` whose symbol is in the
        // builtin registry; a host declaration is resolved through its own
        // foreign signature. Both are answered by the declaration itself.
        let is_builtin = matches!(
            module.bodies.get(index),
            Some(Decl::Foreign {
                body: crate::ast::ForeignBody::Host { symbol },
                ..
            }) if crate::backend::registry::meta(symbol).is_some()
        );
        if is_builtin {
            return Some((owner, module.bodies.get(index)?));
        }
        Some((owner, self.body_of(owner, index)?))
    }

    /// The SIGNATURE a class-constrained definition declares, as visible from
    /// `from`.
    ///
    /// The registry used to keep a name-keyed copy (`constrained_sigs`) because
    /// `TypeEnv` held no `Decl`s — its own comment said so. It holds them now
    /// ([`ModuleInfo::bodies`]), so the signature is read from the DECLARATION
    /// that carries it: `Decl::Eval { sig: Some(..) }`.
    ///
    /// A name-keyed copy across modules was also a defect: a user `gcd a b = 99`
    /// shadowed the Prelude `gcd` in the declaration list while the copy kept the
    /// Prelude's signature, and lowering read a signature off a node that had
    /// none.
    /// The signature a definition's SCHEME denotes, as the `TypeExpr` the
    /// specialisation machinery reads.
    ///
    /// There are TWO representations of a type in this compiler: `TypeExpr`
    /// (written signatures, and everything specialisation is built on —
    /// `sig_func_parts`, `bind_sig_type_vars`, `discharge_def_constraints`) and
    /// `ValueTy` + [`Scheme`] (what inference PRODUCES). A definition without a
    /// written signature therefore had a fully solved type in the second shape
    /// and NONE in the first, so `is_constrained` answered `false` and its body
    /// was lowered WITHOUT the call site's types.
    ///
    /// MEASURED: `countdown n = if n == 0.0 then 0.0 else countdown (n - 1.0)`
    /// inferred `forall v16 v22. (Fractional v16, Eq v16, Num v16, Fractional
    /// v22) => v16 -> v22`, yet `is_constrained("countdown")` was `false`; the
    /// body lowered with `Var(16)` unresolved, the §4.3.4 default took the
    /// first `Num` candidate (`Integer`), and the run faulted with
    /// "`Integer` arithmetic needs `Integer` operands" on `n - 1.0`.
    ///
    /// This is the BRIDGE between the two shapes: a scheme becomes
    /// `forall a b. (C a, …) => a -> b`, with the variable COUNT from
    /// `Scheme::vars` and the context from `Scheme::constraints`. Only a
    /// scheme whose variables can be spelled is bridged — a `TyConApp`
    /// (higher-kinded) variable has no `TypeExpr` spelling here, and guessing
    /// one would be worse than declining.
    pub fn scheme_sig(&self, name: &str, from: ModuleId) -> Option<crate::ast::TypeExpr> {
        let scheme = self.value_scheme(name, from)?;
        self.scheme_to_type_expr(scheme)
    }

    /// [`Self::scheme_sig`]'s conversion, on a scheme in hand.
    pub fn scheme_to_type_expr(&self, scheme: &Scheme) -> Option<crate::ast::TypeExpr> {
        // Names for the quantified variables: `a`, `b`, … in declaration order.
        // The scheme's ids are NOT the `TypeExpr`'s business — a `TypeExpr` is
        // a surface spelling, and its variables are matched by NAME.
        let mut names: HashMap<TypeVarId, String> = HashMap::new();
        for (i, v) in scheme.vars.iter().enumerate() {
            names.insert(*v, placeholder_name(i + 1));
        }
        let mut ty = self.vty_to_type_expr(&scheme.ty.vty, &names)?;
        // The context, with the same variable names.
        let constraints: Vec<(String, String)> = scheme
            .constraints
            .iter()
            .filter_map(|(class, v)| names.get(v).map(|n| (class.clone(), n.clone())))
            .collect();
        if !constraints.is_empty() {
            ty = crate::ast::TypeExpr::TConstrained(constraints, Box::new(ty));
        }
        if !scheme.vars.is_empty() {
            let vars: Vec<String> = scheme
                .vars
                .iter()
                .filter_map(|v| names.get(v).cloned())
                .collect();
            ty = crate::ast::TypeExpr::TForall(vars, Box::new(ty));
        }
        Some(ty)
    }

    /// One `ValueTy` as a `TypeExpr`, or `None` when it cannot be spelled.
    fn vty_to_type_expr(
        &self,
        v: &ValueTy,
        names: &HashMap<TypeVarId, String>,
    ) -> Option<crate::ast::TypeExpr> {
        Some(match v {
            // Unboxed tuples are compiler-only values, but their TYPE is still
            // a `TypeExpr` (`TUnboxedTupleN`) inside compiler-built signatures;
            // map them recursively rather than declining.
            ValueTy::UnboxedTuple1(a) => {
                crate::ast::TypeExpr::TUnboxedTuple1(Box::new(self.vty_to_type_expr(a, names)?))
            }
            ValueTy::UnboxedTuple2(a, b) => crate::ast::TypeExpr::TUnboxedTuple2(
                Box::new(self.vty_to_type_expr(a, names)?),
                Box::new(self.vty_to_type_expr(b, names)?),
            ),
            ValueTy::UnboxedTuple3(a, b, c) => crate::ast::TypeExpr::TUnboxedTuple3(
                Box::new(self.vty_to_type_expr(a, names)?),
                Box::new(self.vty_to_type_expr(b, names)?),
                Box::new(self.vty_to_type_expr(c, names)?),
            ),
            ValueTy::Con(sym, _, args) => {
                let head = self.name_of(*sym);
                let args = args
                    .iter()
                    .map(|a| self.vty_to_type_expr(a, names))
                    .collect::<Option<Vec<_>>>()?;
                if args.is_empty() {
                    crate::ast::TypeExpr::TName(head)
                } else {
                    crate::ast::TypeExpr::TApp(head, args)
                }
            }
            ValueTy::Prim(sym) => crate::ast::TypeExpr::TName(self.name_of(*sym)),
            ValueTy::Thunk(a, r) => crate::ast::TypeExpr::TFunc(
                vec![self.vty_to_type_expr(a, names)?],
                Box::new(self.vty_to_type_expr(r, names)?),
            ),
            ValueTy::Var(id) => crate::ast::TypeExpr::TName(names.get(id)?.clone()),
            // A higher-kinded variable, a dictionary witness and bottom have no
            // surface spelling; declining keeps `is_constrained` honest instead
            // of specialising against a guess.
            ValueTy::TyConVar(_) | ValueTy::TyConApp(..) | ValueTy::Dict(_) | ValueTy::Bottom => {
                return None
            }
            // A nested polytype has no surface `TypeExpr` spelling here (a
            // `TForall` signature is read from the source, not rebuilt from a
            // value type).
            ValueTy::Forall(_) => return None,
        })
    }

    pub fn constrained_sig(&self, name: &str, from: ModuleId) -> Option<&crate::ast::TypeExpr> {
        // A PROJECTION of `value_decl`, not a second walk: the declaration is
        // found once, by name resolution, and this asks whether its signature is
        // constrained. The former loop re-implemented own-then-imports for this
        // one declaration kind, which is how the orders could drift apart.
        self.value_decl(name, from)
            .and_then(|(_, d)| d.sig())
            .filter(|s| crate::types::infer::is_constrained_sig(s))
    }

    /// Whether `name` is a class-constrained definition visible from `from`.
    ///
    /// TWO sources, because a definition may state its context or INFER it:
    /// a written signature (`constrained_sig`) or a scheme whose context is
    /// non-empty ([`Self::scheme_sig`]). Keeping only the first made every
    /// signature-less definition invisible to specialisation — MEASURED:
    /// `countdown` above.
    pub fn is_constrained(&self, name: &str, from: ModuleId) -> bool {
        // A WRITTEN `C a => …` signature is the only thing that makes a
        // definition "deferred" here. An INFERRED context does NOT: a plain
        // `g x = x + 1.0` infers `(Fractional a, Num a) => a -> a` and is still
        // an ordinary eagerly-lowered function.
        //
        // MEASURED taking the inferred context too: `twice`, `double` and `g`
        // started reporting "cannot use class-constrained definition … without
        // applying it", because every polymorphic function looked deferred
        // (23 new gate failures).
        //
        // A recursive definition needs the opposite treatment and asks for it
        // explicitly (`Lowerer::recursive_top_level_def`), which is why the
        // specialisation path consults that rather than widening this.
        self.constrained_sig(name, from).is_some()
    }

    /// The constrained signature of `name`, written or INFERRED.
    ///
    /// Owned because a bridged scheme is built on demand (see
    /// [`Self::scheme_sig`]); the borrowed accessor cannot answer that case.
    pub fn constrained_sig_owned(
        &self,
        name: &str,
        from: ModuleId,
    ) -> Option<crate::ast::TypeExpr> {
        if let Some(written) = self.constrained_sig(name, from) {
            return Some(written.clone());
        }
        self.scheme_sig(name, from)
    }

    /// The `foreign` signature `name` declares, as visible from `from`.
    ///
    /// Read from the DECLARATION (`Decl::Foreign { sig }`) in the module that
    /// wrote it, through the import chain — the same route
    /// [`Self::constrained_sig`] takes. The flat [`Self::foreign_sigs`] map was
    /// the only route before this existed: `resolve("sine")` answered `Unknown`
    /// because a `foreign` declaration never bound its NAME.
    /// The DECLARED signature of a language primitive, as visible from `from`.
    ///
    /// A projection of [`Self::value_decl`], exactly like [`Self::foreign_sig`]:
    /// a `Decl::Builtin` is a value declaration, so it is found by the same
    /// resolution every other value name uses (§5.5.2).
    ///
    /// This is the ONE place a primitive's type is written. It replaces the
    /// hand-written tables that had to agree with each other: `length`'s type
    /// used to live in `infer_collection_call` (460 lines of `match name`) and
    /// `__show_int`'s in `infer_kernel`, beside `ValueBuiltinOp::arity()`.
    pub fn builtin_sig(&self, name: &str, from: ModuleId) -> Option<&crate::ast::TypeExpr> {
        self.foreign_sig(name, from)
    }

    pub fn foreign_sig(&self, name: &str, from: ModuleId) -> Option<&crate::ast::TypeExpr> {
        self.value_decl(name, from).and_then(|(_, d)| match d {
            Decl::Foreign { .. } => d.sig(),
            _ => None,
        })
    }

    /// The RESOLVED type of the expression at `span`, read through the import
    /// chain from `from`.
    ///
    /// The recursive getter over [`ModuleInfo::value_tys`]: this module first,
    /// then its imports depth-first — the same order every other name query uses
    /// ([`Self::resolve`], [`Self::data_of`]), so a
    /// module-level definition's body is reachable exactly like a user
    /// definition's. A Prelude body is not special: it lives in a module, and a
    /// module's resolved types are readable.
    ///
    /// Spans are per-source, so at most one module can answer a given span; the
    /// walk is a lookup, not a merge.
    pub fn value_ty_at(&self, span: (usize, usize), from: ModuleId) -> Option<&ValueTy> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        self.value_ty_at_in(span, from, &mut seen)
    }

    fn value_ty_at_in(
        &self,
        span: (usize, usize),
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
    ) -> Option<&ValueTy> {
        if !seen.insert(m) {
            return None;
        }
        let module = self.modules.get(&m)?;
        if let Some(t) = module.value_tys.get(&span) {
            return Some(t);
        }
        for dep in &module.imports {
            if let Some(t) = self.value_ty_at_in(span, *dep, seen) {
                return Some(t);
            }
        }
        None
    }

    /// The bodies THIS module declares, or an empty slice.
    ///
    /// A single-module lookup: it never follows imports. An EXPORT is such a
    /// question — a module exports what it itself declares.
    /// Every module reachable from `from` through the import graph — `from`
    /// itself FIRST, then its imports depth-first, each visited once.
    ///
    /// This is the set a lowering pass must look at when it asks a question
    /// about BODIES rather than about names: a program can reach an imported
    /// declaration, so a property that decides how that declaration is compiled
    /// (recursive or not) cannot be answered from one module. Returning `from`
    /// first keeps the module being compiled at the head, which is the order a
    /// caller that stops early expects.
    pub fn reachable_modules(&self, from: ModuleId) -> Vec<ModuleId> {
        let mut out: Vec<ModuleId> = Vec::new();
        let mut seen: HashSet<ModuleId> = HashSet::new();
        fn walk(env: &TypeEnv, m: ModuleId, seen: &mut HashSet<ModuleId>, out: &mut Vec<ModuleId>) {
            if !seen.insert(m) {
                return;
            }
            out.push(m);
            if let Some(module) = env.modules.get(&m) {
                for dep in module.imports.clone() {
                    walk(env, dep, seen, out);
                }
            }
        }
        walk(self, from, &mut seen, &mut out);
        out
    }

    pub fn own_bodies(&self, module: ModuleId) -> &[Decl] {
        self.modules
            .get(&module)
            .map(|m| m.bodies.as_slice())
            .unwrap_or(&[])
    }

    /// The id of the module named `name`, if this environment has it.
    ///
    /// A name→id lookup for a caller that knows a module by SPELLING rather
    /// than by id — the registry resolves by name, so its callers do too.
    pub fn module_named(&self, name: &str) -> Option<ModuleId> {
        self.modules
            .iter()
            .find(|(_, m)| m.name == name)
            .map(|(id, _)| *id)
    }

    /// Record that the module being registered imports `module`.
    ///
    /// Idempotent: an import listed twice is still one route. The import list is
    /// what [`Self::resolve`] walks, so a repeat would only cost a lookup.
    pub fn add_import(&mut self, module: ModuleId, imported: ModuleId) {
        if let Some(info) = self.modules.get_mut(&module) {
            if !info.imports.contains(&imported) {
                info.imports.push(imported);
            }
        }
    }

    /// Drop the import edge `module → imported` (§5.6.1: an explicit
    /// `import Prelude (…)` suppresses the automatic one).
    pub fn remove_import(&mut self, module: ModuleId, imported: ModuleId) {
        if let Some(info) = self.modules.get_mut(&module) {
            info.imports.retain(|i| *i != imported);
            info.import_specs.remove(&imported);
        }
    }

    /// Record the IMPORT SPEC of one edge (§5.3.1).
    ///
    /// The spec belongs to the EDGE, not to the module: the same module may be
    /// imported twice under different specs (`import A (x)` and
    /// `import qualified A`), and §5.3 makes the effects cumulative.
    pub fn set_import_spec(
        &mut self,
        module: ModuleId,
        imported: ModuleId,
        spec: Option<crate::ast::ImportSpec>,
    ) {
        let Some(info) = self.modules.get_mut(&module) else {
            return;
        };
        if let Some(spec) = spec {
            info.import_specs.insert(imported, spec);
        }
    }

    /// What `name` denotes when read from `from`.
    ///
    /// Haskell 2010 §5.5.2 decides all four answers:
    ///
    /// * The module's OWN declarations and those of its imports are the routes.
    ///   Deduplicating by ENTITY `(module, name)` is what makes one entity behind
    ///   several routes a single answer — the Report's `d`, exported by `B` and
    ///   by `C`, is still `d`.
    /// * Two DISTINCT entities (`B.x` and `C.x`) are `Ambiguous`. The Report
    ///   reports the error at the USE, never at the declaration.
    /// * A capability is not an entity at all, so a declaration of its name
    ///   shadows it rather than colliding.
    pub fn resolve(&self, name: &str, space: NameSpace, from: ModuleId) -> Resolution<'_> {
        // THE SEARCH IS RECURSIVE, in this order:
        //
        //   1. this module's OWN declarations;
        //   2. the compiler-seeded CAPABILITIES (ownerless, so globally visible);
        //   3. its dependencies' EXPORTS, descending the same chain for each.
        //
        // An import chain is transitive: a module that imports `prelude` also
        // reaches what `prelude` imports, which is how `Integer` (declared by
        // `primitives`) arrives in a user module. §5.5.2 fixes what happens when
        // two DISTINCT entities are reachable: the use is ambiguous — while the
        // SAME entity reached by several routes stays one entity.
        // THE RESERVED PREFIX `__`.
        //
        // A `__`-prefixed name is answered by the COMPILER module that declares
        // it. A program's own `__fault` / `__ratio_percent` / `__gcd` is
        // therefore not a binding for anybody — not for the program, not for an
        // inlined instance body. Before this rule the parser bound the spelling
        // to a kernel NODE and never resolved it at all; with the node gone,
        // resolution carries the reservation instead of the syntax.
        //
        // NOT NARROWED TO THE KERNEL SET YET (OD-152). The exact-set version is
        // measurably wrong for a DIFFERENT reason than it looks: `Compiler`'s
        // `__show_*` declarations are registered LAZILY, so while the prelude is
        // being typed `Compiler` sometimes does not declare `__show_double` yet
        // — MEASURED, back to back in one run: `DEP __show_double Compiler ->
        // has_it=true`, then `has_it=false`. Narrowing the predicate therefore
        // made the PRELUDE's own `show` fail (`from_rational_converts_a_user_
        // built_ratio`, latched resource exhaustion), not a program's. The
        // ordering defect is the blocker; the predicate is correct.
        // THE RESERVED PREFIX `__`.
        //
        // A `__`-prefixed name is answered by the COMPILER module that declares
        // it, so a program's own `__fault` / `__ratio_percent` / `__gcd` is not
        // a binding for anybody — not for the program, not for an inlined
        // instance body. Before this rule the parser bound the spelling to a
        // kernel NODE and never resolved it; with the node gone, resolution
        // carries the reservation instead of the syntax.
        //
        // NOT YET NARROWED TO THE EXACT KERNEL SET (OD-152). Narrowing is
        // measurably right for the surface (`__show_int 1` must not compile) but
        // is blocked by TWO other things, both measured: `Compiler`'s `__show_*`
        // declarations are seeded LAZILY (`DEP __show_double Compiler ->
        // has=true` then `has=false` inside one run), and the remaining
        // `value_builtin` table still answers them when resolution does not.
        // Narrowing without those made the PRELUDE's own `show` fail
        // (`from_rational_converts_a_user_built_ratio`, latched exhaustion).
        // NO RESERVED `__` PREFIX.
        //
        // This arm answered EVERY `__`-name from `Compiler`, whatever the asking
        // module imported — which made those names visible to programs
        // (`x = __show_int` compiled) and, worse, hid a real defect: the Prelude's
        // own `show x = __show_double x` was typed under `Main`, so the builtin
        // lookup missed and the arm was the only thing keeping `show` working.
        //
        // The defect is now fixed where it belongs — `Expr::Ref` carries its
        // owner and inference resolves from it — so a `__`-name is an ordinary
        // declaration of `Compiler`: reachable from a module that imports
        // `Compiler` (§5.5.2), and nowhere else. MEASURED after removing it:
        // `show (1.0 :: Double)`, `show (1 :: Int)`, `gcd 12 18` and
        // `fromRational (1 % 2)` all still compile (they are Prelude bodies,
        // which do import `Compiler`), while `x = __show_int` in a program is
        // `unknown identifier`.
        let mut routes: Vec<&NameBinding> = Vec::new();
        let mut seen: HashSet<ModuleId> = HashSet::new();
        self.collect_routes(name, space, from, &mut seen, &mut routes);
        match routes.len() {
            1 => Resolution::Declared(routes[0]),
            0 => Resolution::Unknown,
            _ => Resolution::Ambiguous(routes),
        }
    }

    /// Collect the entities declaring `name` along the import chain from `m`.
    ///
    /// Depth-first, in import order, `seen` guarding a cycle. `routes` is keyed
    /// by MODULE, so one entity reached by several chains is one entry — §5.5.2's
    /// "the same entity is brought into scope by two routes".
    fn collect_routes<'a>(
        &'a self,
        name: &str,
        space: NameSpace,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
        routes: &mut Vec<&'a NameBinding>,
    ) {
        if !seen.insert(m) {
            return;
        }
        if let Some(one) = self.declared_in(m, name, space) {
            if !routes.iter().any(|r| r.module == m) {
                routes.push(one);
                // NO EARLY RETURN: a local declaration does NOT shadow an
                // import — it makes every unqualified USE of the name
                // `Ambiguous` (Haskell 2010 §5.6.2, which spells out the very
                // `null` case: "The latter would be ambiguous without the
                // hiding(null) on the import Prelude statement … there is
                // little danger of accidentally shadowing Prelude names").
                //
                // MEASURED on GHC 9.10.3, all three states, same program shape:
                //
                //   data Foo = Just Int; Name NOT imported  -> 0 errors
                //   data Foo = Just Int; Name imported      -> Ambiguous occurrence
                //   data Foo = Just Int; Name HIDDEN        -> 0 errors
                //
                // and the case the previous comment called a "false ambiguity"
                // is a REAL one in GHC:
                //
                //   data Maybe = Maybe { v :: Double }; g (Maybe x) = x
                //     -> Ambiguous occurrence 'Maybe'
                //          either 'Prelude.Maybe' … or 'M1.Maybe'
                //
                // The distinction that matters is NOT "local vs imported" but
                // "reachable through an import or not", and the `import_allows`
                // gate on each edge already answers that: a name that is not
                // imported, or is hidden, never enters `routes`.
            }
        }
        // ONE STEP, AND ONLY ITS OWN DECLARATIONS.
        //
        // `m`'s declarations were checked above. Each DIRECT import is then
        // asked only what IT declares — its own imports are never followed.
        //
        // So: A imports B, B imports C ⟹ A gets B's declarations and NOT C's.
        // A module is not a channel for what it happens to import.
        //
        // MEASURED before this: the walk recursed through the whole graph, so
        // `Main → lazy-prelude → prelude → primitives → Compiler` handed a
        // program every `Compiler` name — `__show_int 1` compiled and `IS`
        // resolved. MEASURED on GHC 9.10.3 that a module does not pass on what it
        // imports.
        //
        // INSTANCES ARE EXEMPT (§5.4): they are transitive over the whole chain
        // and cannot be named in a list, so their collection is a separate walk
        // that never comes here.
        for dep in self.imports_of(m).iter().copied() {
            if !seen.insert(dep) {
                continue;
            }
            // §5.3.1 — THE IMPORT SPEC GATES THIS EDGE.
            //
            // Three forms, and the report gives all three:
            //   * no spec: everything the module exports;
            //   * `(x, T(..))`: ONLY the listed names, and a type's members
            //     travel with it (`T(..)` = all of them, `T(C1,C2)` = those);
            //   * `hiding (x)`: everything EXCEPT the listed names.
            //
            // The gate is per EDGE, never per module: §5.3 makes several imports
            // of one module cumulative, so `import A (x)` plus `import qualified
            // A` puts `x` AND everything else in scope.
            if !self.import_allows(m, dep, name, space) {
                continue;
            }
            // The dependency DECLARES the name: the binding is its own.
            if let Some(one) = self.declared_in(dep, name, space) {
                if !routes.iter().any(|r| r.module == dep) {
                    routes.push(one);
                }
                continue;
            }
            // The dependency RE-EXPORTS a name it imports (Haskell 2010 §5.2:
            // "an entity that it declares, or that it imports from some other
            // module"). §9's Prelude is exactly this for `Int`, `Maybe`, the
            // tuples: their REPRESENTATIONS are `Compiler`'s, and §9's export
            // list names them. The binding is still the DECLARING module's — an
            // entity reached by two routes is one entity (§5.5.2) — which is why
            // the search continues into the re-exporting module's OWN imports,
            // one more step and no further.
            // `exports_name` is the ONE rule (§5.2): it answers the written
            // list's three forms — a declared name, a subordinate
            // (`T(..)`/`T(C1)`), and `module M` (`§5.2` form 3). Asking the list
            // for a literal match instead missed the RE-EXPORT entirely:
            // MEASURED, `Data.Array`'s `module Data.Ix` entry did not hand out
            // `rangeSize`, so `import Data.Array` left it unknown.
            let reexports = self.exports_name(dep, name, space);
            if !reexports {
                continue;
            }
            for origin in self.imports_of(dep).iter().copied() {
                if let Some(one) = self.declared_in(origin, name, space) {
                    if !routes.iter().any(|r| r.module == origin) {
                        routes.push(one);
                    }
                    break;
                }
            }
        }
    }

    /// Whether the edge `from → dep` lets `name` through — Haskell 2010 §5.3.1.
    ///
    /// No spec means "all the entities exported by the specified module". A
    /// written list means ONLY its entries; `hiding` means everything else.
    /// The subordinate-name forms matter here: `import A (T(..))` brings `T`'s
    /// constructors with it, and `import A (T(C1))` brings `C1` but not `C2`.
    fn import_allows(&self, from: ModuleId, dep: ModuleId, name: &str, space: NameSpace) -> bool {
        // List syntax (`[]`, `:`) is built into the language (Haskell 2010
        // §3.7), so an import list never hides it — GHC 9.10.3 compiles
        // `import Prelude (print)` followed by `1 : []`.
        if matches!(name, ":" | "[]") && space == NameSpace::Con {
            return true;
        }
        let Some(spec) = self
            .modules
            .get(&from)
            .and_then(|i| i.import_specs.get(&dep))
        else {
            return true;
        };
        let listed = spec.items.iter().any(|item| {
            // The name itself.
            if item.name == name {
                return true;
            }
            // A SUBORDINATE name (§5.2 items 2–3): `T(..)` or `T(C1, C2)` names
            // the type/class, and the listed constructors/methods/fields are
            // brought in with it. `all_members` covers `T(..)`.
            if item.name.is_empty() {
                return false;
            }
            self.subordinate_of(
                dep,
                &item.name,
                item.all_members,
                &item.members,
                name,
                space,
            )
        });
        if spec.hiding {
            // `hiding (x)`: everything EXCEPT the listed names.
            !listed
        } else {
            listed
        }
    }

    /// Whether `name` is a subordinate of the entity `owner` in module `dep`:
    /// a constructor/field (for a type) or a method (for a class), per §5.2.
    fn subordinate_of(
        &self,
        dep: ModuleId,
        owner: &str,
        all_members: bool,
        members: &[String],
        name: &str,
        space: NameSpace,
    ) -> bool {
        if members.contains(&name.to_string()) {
            return true;
        }
        if !all_members {
            return false;
        }
        // `T(..)`: every constructor of the DATA type `owner`.
        if space == NameSpace::Var {
            if let Some(info) = self.data_of(owner, dep) {
                if let Some(units) = info.constructors().iter().find(|c| c.name == name) {
                    let _ = units;
                    return true;
                }
            }
            // `C(..)`: every method of the CLASS `owner`.
            if let Some(class) = self.class_of(owner, dep) {
                if class.methods.iter().any(|(m, _)| m == name) {
                    return true;
                }
            }
        }
        false
    }

    /// Whether `m` EXPORTS `name` — Haskell 2010 §5.2.
    ///
    /// Three answers, and the report gives all three:
    ///   * a written list: the name must be in it (it may name an entity `m`
    ///     declares OR one it imports — §5.2);
    ///   * no list: `m` must DECLARE it ("all values, types and classes
    ///     **defined in the module** are exported, but **not those that are
    ///     imported**");
    ///   * `Some([])`: nothing.
    fn exports_name(&self, m: ModuleId, name: &str, space: NameSpace) -> bool {
        match self.modules.get(&m).map(|i| &i.exports) {
            Some(Some(list)) => {
                // §5.2 gives a written list THREE kinds of entry, and the third
                // is the RE-EXPORT:
                //
                //   > The export list … is a list of entities that the module
                //   > exports … Each entity may be:
                //   >   1. a value, type or class declared in the module;
                //   >   2. … its constructors/methods/fields;
                //   >   3. `module M` — EVERY entity `M` exports.
                //
                // Form 3 was not implemented, so `Data.Array` could not hand out
                // `Data.Ix`'s index vocabulary. MEASURED: GHC compiles
                // `import Data.Array` followed by `rangeSize (1,4)`, while rill
                // answered "unknown identifier `rangeSize`".
                if list.iter().any(|n| n == name) {
                    return true;
                }
                // §5.2 FORM 2: `C(m1, …, mn)` — the entity and the members it
                // brings with it. On the EXPORT side this is what lets a module
                // hand out a CLASS and its methods (or a type and its
                // constructors) without naming each one: `Foldable(..)` is every
                // method, `Foldable(length, sum)` is exactly those two.
                //
                // MEASURED WHY IT IS NEEDED HERE AND NOT ONLY ON IMPORTS: GHC's
                // `Prelude` re-exports a SUBSET of `Foldable`'s methods
                // (`toList`/`fold`/`foldMap'`/`foldr'` are `not in scope`), so
                // the surface cannot be stated by the bare class name and
                // cannot be stated by a flat name list either — a flat list
                // cannot say that `length` ARRIVES WITH ITS CLASS. The same
                // `subordinate_of` rule that
                // answers `import A (T(..))` answers this, because §5.2 gives the
                // export list the same three entry forms as §5.3.1 gives the
                // import specification.
                for entry in list {
                    let Some((all_members, members)) = self.written_members(m, entry) else {
                        // The entry carries no parentheses: it names itself and
                        // nothing else (`Foldable`, bare, exports no method).
                        continue;
                    };
                    if self.subordinate_of(
                        self.declaring_module_of_any(entry, m).unwrap_or(m),
                        entry,
                        all_members,
                        &members,
                        name,
                        space,
                    ) {
                        return true;
                    }
                }
                self.reexported_by(list, m, name, space)
            }
            Some(None) => self.declared_in(m, name, space).is_some(),
            None => false,
        }
    }

    /// The MEMBERS an export list attaches to a written `C(…)` entry.
    ///
    /// `exports` keeps one flat string per entry, so `Foldable(length, sum)` is
    /// stored as `Foldable`; this reads the written member list back from the
    /// module's parsed header. An entry that omits the parentheses (`Foldable`,
    /// no members) is not the same as `Foldable(..)`, and neither is guessed
    /// here: `None` means the entry carries no member specification, so the
    /// class name alone is exported.
    fn written_members(&self, m: ModuleId, owner: &str) -> Option<(bool, Vec<String>)> {
        let specs = &self.modules.get(&m)?.export_members;
        let item = specs.iter().find(|i| i.name == owner)?;
        if item.all_members {
            Some((true, Vec::new()))
        } else if !item.members.is_empty() {
            Some((false, item.members.clone()))
        } else {
            None
        }
    }

    /// §5.2 form 3: whether one of `list`'s `module X` entries exports `name`.
    ///
    /// The entries are stored with the `module ` prefix removed and a leading
    /// marker that cannot collide with a declared name, so an ordinary export
    /// and a re-export share one list without ambiguity.
    ///
    /// `X` must be a module this one IMPORTS — the report's list names entities
    /// "imported from some other module", so a re-export of something unreachable
    /// is not an export at all. The search therefore walks the import edges and
    /// asks each target that answers to the name `X`, which keeps the edge (and
    /// its spec) in the loop.
    fn reexported_by(&self, list: &[String], _m: ModuleId, name: &str, space: NameSpace) -> bool {
        for entry in list {
            let Some(module_name) = entry.strip_prefix(REEXPORT_PREFIX) else {
                continue;
            };
            let Some(target) = self.module_named(module_name) else {
                continue;
            };
            if self.exports_name(target, name, space) {
                return true;
            }
        }
        false
    }

    /// The modules `from` imports.
    pub(crate) fn imports_of(&self, from: ModuleId) -> &[ModuleId] {
        self.modules
            .get(&from)
            .map(|m| m.imports.as_slice())
            .unwrap_or(&[])
    }

    /// The name of a module id, for diagnostics.
    pub fn module_name(&self, id: ModuleId) -> &str {
        self.module_names
            .get(&id)
            .map(String::as_str)
            .unwrap_or("<unknown>")
    }

    /// Every VALUE scheme the module `id` OWNS, with its name.
    ///
    /// A scheme belongs to the module that DECLARES it, so a seeding pass reads
    /// the owner's table instead of carrying a flat copy beside it. A name whose
    /// scheme has not reached `Final` has no stable type yet and is skipped.
    pub fn module_value_schemes(&self, id: ModuleId) -> Vec<(String, Scheme)> {
        let Some(info) = self.modules.get(&id) else {
            return Vec::new();
        };
        let mut out: Vec<(String, Scheme)> = Vec::new();
        for ((name, space), decl) in &info.values {
            if !matches!(space, NameSpace::Var) {
                continue;
            }
            if let SchemeState::Final { scheme, .. } = &decl.scheme {
                out.push((name.clone(), scheme.clone()));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Record `m`'s export list (Haskell 2010 §5.2).
    pub fn set_module_exports(&mut self, m: ModuleId, exports: Option<Vec<String>>) {
        if let Some(info) = self.modules.get_mut(&m) {
            info.exports = exports;
        }
    }

    /// Record the MEMBERS a written export list attaches to its entries — §5.2
    /// form 2. Called beside [`Self::set_module_exports`], which stores the flat
    /// names: the two halves of one list, from one header.
    pub fn set_module_export_members(&mut self, m: ModuleId, members: Vec<crate::ast::ImportItem>) {
        if let Some(info) = self.modules.get_mut(&m) {
            info.export_members = members;
        }
    }

    /// Record one module's declaration of `name`.
    ///
    /// This is the ONLY writer of [`Self::bindings`], and the only place that
    /// decides a name is a duplicate: GHC 9.10.3 answers `Multiple declarations
    /// of 'P'` when one module declares a name twice, and accepts the
    /// declaration when two DIFFERENT modules each declare it (reporting the
    /// ambiguity only at the use). Both facts read off this one comparison.
    pub fn bind(
        &mut self,
        name: &str,
        module: ModuleId,
        kind: NameKind,
    ) -> Result<(), CompileError> {
        // The module is the FRAME the caller is compiling, never ambient state.
        let space = kind.space();
        // Duplicate check in the OWNER's own table: one module declaring a name
        // twice is an error (§4.4.1), two modules declaring it is not (the
        // ambiguity belongs to the USE, §5.5.2).
        if self
            .symbols
            .get(&module)
            .is_some_and(|syms| syms.declared.contains_key(&(name.to_string(), space)))
        {
            return Err(CompileError::Type {
                msg: format!("Multiple declarations of `{name}`"),
                span: Span::new(0, 0),
            });
        }
        let binding = NameBinding {
            module,
            space,
            kind,
        };
        // THE OWNER TABLE IS THE ONLY STORE. There is no second, flat table to
        // keep in step: a declaration lives in its module's `symbols`, and every
        // query reads it back through `declarations_of`.
        self.symbols
            .entry(module)
            .or_default()
            .declared
            .insert((name.to_string(), space), binding);
        Ok(())
    }

    /// The declaration `name` that `module` ITSELF declares, if any.
    ///
    /// This is a single-module lookup: it never follows imports. Resolution
    /// (`resolve`) is what walks the routes.
    /// The declaration of `name` in `space` that `module` ITSELF declares.
    ///
    /// The space is a parameter, not a filter applied afterwards: a TYPE and a
    /// VALUE of one spelling are different entities (`[]` is both), so a caller
    /// that knows which it wants says so, and a caller that does not must ask
    /// twice.
    pub fn declared_in(
        &self,
        module: ModuleId,
        name: &str,
        space: NameSpace,
    ) -> Option<&NameBinding> {
        self.symbols
            .get(&module)?
            .declared
            .get(&(name.to_string(), space))
    }

    /// The declared DATA shape `name` denotes when read from `from`.
    ///
    /// `None` for a capability with no shape (`Set`, `Map`) — a name can be a
    /// type constructor with nothing for `DataInfo` to hold.
    pub fn data_of(&self, name: &str, from: ModuleId) -> Option<&DataInfo> {
        let binding = match self.resolve(name, NameSpace::TyCon, from) {
            Resolution::Declared(b) => b,
            _ => return None,
        };
        match &binding.kind {
            NameKind::Sum { data: d, .. } => Some(d),
            // A HANDLE has no shape to hand out: it is nameable only.
            NameKind::Handle { .. } => None,
            // A CONTAINER is arity-only: no constructors, nothing for
            // `DataInfo` to hold, but its values are ordinary data. Answering
            // `None` is what makes `is_comparable_declaration` derive no
            // instance — which is why the CONTAINER arm must be tried
            // separately by the callers that ask "can this be compared".
            NameKind::Container { .. } => None,
            // A CONSTRUCTOR answers with the shape of the type it BUILDS,
            // resolved in the module that declared it. It is a value-space name,
            // so it carries no shape of its own.
            NameKind::Constructor { of, .. } => self
                .symbols
                .get(&binding.module)
                .and_then(|syms| syms.declared.get(&(of.clone(), NameSpace::TyCon)))
                .and_then(|b| match &b.kind {
                    NameKind::Sum { data: d, .. } => Some(d),
                    _ => None,
                }),
            _ => None,
        }
    }

    /// The SUM a constructor belongs to, as declared in `owner` — the module
    /// whose text wrote the pattern.
    ///
    /// A constructor pattern DENOTES an entity (§5.5.2), so the declaration that
    /// owns it is the one in the module that wrote it. Resolving the spelling in
    /// the reader's scope instead let a user `data Tuple2 = MyPair Double`
    /// answer for the Prelude's own `(st, a)` — measured, and the reason every
    /// method with a pair pattern failed.
    ///
    /// `owner` is `ModuleId::default()` when the node carries no stamp (a
    /// compiler-built tree before adoption), in which case there is nothing to
    /// honour and the caller falls back to its own scoped walk.
    pub fn own_ctor_sum(&self, ctor: &str, owner: ModuleId) -> Option<(String, ValueTy)> {
        // The `ValueTy` never carried the sum's arguments, so it was always a
        // type CONSTRUCTOR used where a TYPE belongs — `Con(Tuple2, [])`. It is
        // kept only for the queries that read the NAME; see
        // `own_ctor_sum_name`, which is what a scope-honouring caller wants.
        self.own_ctor_sum_name(ctor, owner)
            .map(|n| (n.clone(), ValueTy::con_named(self, &n, owner, Vec::new())))
    }

    /// The sum NAME a constructor belongs to, as declared in `owner`.
    pub fn own_ctor_sum_name(&self, ctor: &str, owner: ModuleId) -> Option<String> {
        let syms = self.symbols.get(&owner)?;
        for ((name, space), binding) in &syms.declared {
            if *space != NameSpace::TyCon {
                continue;
            }
            let NameKind::Sum { data, .. } = &binding.kind else {
                continue;
            };
            if data.constructor(ctor).is_some() {
                return Some(name.clone());
            }
        }
        None
    }

    /// The DECLARED ARITY of the sum that `ctor` belongs to, read from the
    /// declaration that HAS the constructor rather than by re-resolving the
    /// type's spelling.
    ///
    /// `arity_of(sum_name, from)` resolves the NAME in `from`'s scope, which is
    /// a different question and can answer a different declaration. MEASURED,
    /// and this is why the tuple broke while every other constructor did not:
    /// the arity is used as `(0..arity).map(fresh)`, so a wrong answer of 0 is
    /// INVISIBLE for a type with arity 0 (`Int`, `Double`, `Char`, `Integer`,
    /// `Bool` — every non-parameterised type) and only shows up for a
    /// PARAMETERISED one, where 0 produces `Con(Tuple2, [])` instead of
    /// `Con(Tuple2, [a, b])`.
    pub fn ctor_sum_arity_at(&self, ctor: &str, owner: ModuleId) -> Option<usize> {
        let syms = self.symbols.get(&owner)?;
        for ((_, space), binding) in &syms.declared {
            if *space != NameSpace::TyCon {
                continue;
            }
            if let NameKind::Sum { data, arity } = &binding.kind {
                if data.constructor(ctor).is_some() {
                    return Some(*arity);
                }
            }
        }
        None
    }

    /// The payload types of `ctor` as declared in `owner`.
    pub fn constructor_payload_at(&self, ctor: &str, owner: ModuleId) -> Option<Vec<ValueTy>> {
        let syms = self.symbols.get(&owner)?;
        for ((name, space), binding) in &syms.declared {
            let _ = name;
            if *space != NameSpace::TyCon {
                continue;
            }
            let NameKind::Sum { data, .. } = &binding.kind else {
                continue;
            };
            if let Some(fields) = data.fields_of(ctor) {
                return Some(fields.iter().map(|f| f.ty.clone()).collect());
            }
        }
        None
    }

    /// The declared shape a TYPED NAME denotes, looked up by the module the
    /// name was WRITTEN in.
    ///
    /// `data_of(name, from)` re-resolves the SPELLING in `from`'s scope, so a
    /// user declaration of the same name can answer for a type the caller
    /// already had in hand. A `ValueTy::Con` is such a handle: it names a
    /// constructor application, and the module that wrote THAT type is the one
    /// whose declaration it denotes (Haskell 2010 §5.5.2 — `<module>.<name>` is
    /// the entity identity).
    ///
    /// MEASURED, and this is the whole OD-158 family: with
    /// `data Tuple2 = MyPair Double` in a program, the Prelude's own
    /// `Monad IO` body — `case p of { (st, a) -> … }` — was read against the
    /// USER's one-field type and reported `cannot unify Tuple2 with (State#
    /// World, a)`; the ST bind and `fmap` failed the same way. Every METHOD
    /// carrying a pair pattern broke, not just `(>>=)`: the lookup was by
    /// spelling, and the spelling was overloaded.
    pub fn data_of_at(&self, name: &str, owner: ModuleId) -> Option<&DataInfo> {
        match &self
            .symbols
            .get(&owner)?
            .declared
            .get(&(name.to_string(), NameSpace::TyCon))?
            .kind
        {
            NameKind::Sum { data: d, .. } => Some(d),
            _ => None,
        }
    }

    /// The declared DATA shape `name` has in the module that DECLARES it.
    ///
    /// A single-module lookup: it never follows imports. Used when a caller
    /// already knows the owner and must read the owner's own declaration, which
    /// is how a constructor's shape and an acyclicity walk are resolved.
    pub fn data_of_owned(&self, name: &str, module: ModuleId) -> Option<&DataInfo> {
        match &self
            .symbols
            .get(&module)?
            .declared
            .get(&(name.to_string(), NameSpace::TyCon))?
            .kind
        {
            NameKind::Sum { data: d, .. } => Some(d),
            _ => None,
        }
    }

    /// The module that DECLARES `name`, with its binding.
    ///
    /// The lookup is by construction unambiguous — a name declared by two
    /// modules has no single owner — so it answers `None` in that case rather
    /// than picking one. Only registry-wide integrity checks ask this; a name
    /// query on behalf of a module goes through [`Self::resolve`].
    /// The module that declares `name` in the VALUE space, from `from`.
    ///
    /// The SCOPE-INDEPENDENT answer a reference falls back to when the module
    /// its text was written in cannot see the name: one entity, resolved in the
    /// right scope.
    pub fn declaring_module_of_any(&self, name: &str, from: ModuleId) -> Option<ModuleId> {
        if let Resolution::Declared(b) = self.resolve(name, NameSpace::Var, from) {
            return Some(b.module);
        }
        // NOT VISIBLE FROM HERE, BUT DECLARED SOMEWHERE — and a body being
        // lowered is text from ONE module, so the entity is not ambiguous: the
        // scope the call site asked was simply not the text's (§5.5.2, where an
        // inlining site is not a scope). The scan is over the VALUE space and
        // takes the lowest module id for determinism when a name is genuinely
        // declared twice — that case is `Ambiguous` at the USE, which this
        // fallback never decides.
        let mut ids: Vec<ModuleId> = self
            .symbols
            .iter()
            .filter(|(_, syms)| {
                syms.declared
                    .contains_key(&(name.to_string(), NameSpace::Var))
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.first().copied()
    }

    fn declaring_module_of(&self, name: &str) -> Option<(ModuleId, &NameBinding)> {
        let mut found: Option<(ModuleId, &NameBinding)> = None;
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(b) = self.symbols[&id]
                .declared
                .get(&(name.to_string(), NameSpace::TyCon))
            {
                if found.is_some() {
                    return None;
                }
                found = Some((id, b));
            }
        }
        found
    }

    /// The module that DECLARES the entity §5.5.2 resolves `name` to from `from`.
    ///
    /// [`Self::resolve`] answers the module a name is VISIBLE through, which for
    /// a re-export is the re-exporting module (`Prelude` for `cons`, whose
    /// declaration is `RLC.base`'s). That module has no `values` entry for the
    /// name — it does not declare it — so a caller that reads a SCHEME from
    /// `modules[owner].values` must ask the DECLARING module instead.
    ///
    /// MEASURED: `import Prelude (head); x = head [1.0]` failed with
    /// `unknown identifier cons`, because lowering `head`'s body resolves
    /// `cons` through `Prelude` and `Prelude.values["cons"]` is absent.
    /// The SCHEME `name` denotes for a reader in `from` (§5.5.2).
    ///
    /// [`Self::declaring_module_visible_from`] answers WHICH module declares the
    /// name; this answers what that module SAYS about it. The two are one rule
    /// asked twice, so a caller does not have to repeat the resolution steps:
    /// a re-export makes `Prelude` the module a name is visible THROUGH, while
    /// the scheme lives in the module that DECLARES it.
    ///
    /// MEASURED, and the reason it exists: inference's application path looked
    /// only in the CURRENT module's in-flight declarations, so a name imported
    /// from another module was not found there and fell through to the generic
    /// fallback — where `foldlOverList f z xs`, written against a declaration
    /// in `Data.Foldable`, was not typed as that declaration's application.
    pub fn visible_value_scheme(&self, name: &str, from: ModuleId) -> Option<Scheme> {
        let owner = self.declaring_module_visible_from(name, from)?;
        // The OWNER is the frame the question is asked in: a method's scheme
        // lives on the class's `NameKind`, not in `values`, so the record walk
        // alone would answer `None` for it.
        self.value_scheme(name, owner).cloned()
    }

    pub fn declaring_module_visible_from(&self, name: &str, from: ModuleId) -> Option<ModuleId> {
        // THE SURFACE DECIDES, like every other name question (§5.2): a
        // `resolve` that reaches a declaration already names the declaring
        // module. A multi-hop re-export is still followed, but only through
        // modules whose surface actually re-exports `name`; walking raw
        // imports exposed `__show_int` (declared in RLC.base) to every
        // program through Prelude.
        if let Resolution::Declared(b) = self.resolve(name, NameSpace::Var, from) {
            return Some(b.module);
        }
        let mut seen: HashSet<ModuleId> = HashSet::new();
        let mut stack: Vec<ModuleId> = vec![from];
        stack.extend(self.imports_of(from).iter().copied());
        while let Some(m) = stack.pop() {
            if !seen.insert(m) {
                continue;
            }
            if self.declared_in(m, name, NameSpace::Var).is_some() {
                return Some(m);
            }
            if m != from && !self.exports_name(m, name, NameSpace::Var) {
                continue;
            }
            stack.extend(self.imports_of(m).iter().copied());
        }
        None
    }

    /// The declared NEWTYPE `name` denotes when read from `from`.
    pub fn newtype_of(&self, name: &str, from: ModuleId) -> Option<&NewtypeInfo> {
        match self.resolve(name, NameSpace::TyCon, from) {
            Resolution::Declared(b) => match &b.kind {
                NameKind::Newtype(n) => Some(n),
                _ => None,
            },
            _ => None,
        }
    }

    /// Every declared CLASS `(name, info)` that `from` can see.
    pub fn class_entries_from(&self, from: ModuleId) -> Vec<(String, ClassInfo)> {
        let mut out = Vec::new();
        for id in self.visible_modules(from) {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            let mut names: Vec<&(String, NameSpace)> = syms.declared.keys().collect();
            names.sort();
            for key in names {
                let n = &key.0;
                if let NameKind::Class(c) = &syms.declared[key].kind {
                    out.push((n.clone(), c.clone()));
                }
            }
        }
        out
    }

    /// The declaration of class `name` in the module that DECLARES it.
    ///
    /// [`Self::class_of`] resolves from a reader's scope and reports `Ambiguous`
    /// when two modules declare the name. A caller that already holds the class
    /// NAME (from [`Self::class_of_method`], which scans declarations) needs the
    /// declaration's own contents, and the owner is the only module that has
    /// them.
    pub fn class_owner_of(&self, name: &str) -> Option<(&ClassInfo, ModuleId)> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(NameKind::Class(info)) = self.symbols[&id]
                .declared
                .get(&(name.to_string(), NameSpace::TyCon))
                .map(|b| &b.kind)
            {
                return Some((info, id));
            }
        }
        None
    }

    /// The declared CLASS `name` denotes when read from `from`.
    pub fn class_of(&self, name: &str, from: ModuleId) -> Option<&ClassInfo> {
        match self.resolve(name, NameSpace::TyCon, from) {
            Resolution::Declared(b) => match &b.kind {
                NameKind::Class(c) => Some(c),
                _ => None,
            },
            _ => None,
        }
    }

    /// The TYPE-CONSTRUCTOR ARITY of `name`, read from `from`.
    ///
    /// The ONE answer to the kind question. It replaces the old cascade over
    /// four tables (`ctor_kinds` ?? `data_arities` ?? `newtypes` ?? `data_types`),
    /// which had already drifted: `Tape` and `STArray` were in TWO of them.
    pub fn arity_of(&self, name: &str, from: ModuleId) -> Option<usize> {
        match self.resolve(name, NameSpace::TyCon, from) {
            Resolution::Declared(b) => match &b.kind {
                NameKind::Handle { arity } | NameKind::Container { arity } => Some(*arity),
                NameKind::Newtype(n) => Some(n.arity()),
                NameKind::Sum { arity, .. } => Some(*arity),
                _ => None,
            },
            _ => None,
        }
    }

    /// The declared SIGNATURE of `name`, as visible from `from`.
    ///
    /// The ONE signature accessor: the `TypeExpr` attached to the value
    /// declaration `name` (source `Decl::Eval` or compiler `Decl::Foreign`),
    /// resolved through the ordinary module scope. Location and body source
    /// do not create a second signature store.
    pub fn signature_of(&self, name: &str, from: ModuleId) -> Option<&crate::ast::TypeExpr> {
        self.value_decl(name, from).and_then(|(_, d)| d.sig())
    }

    /// How many modules declare `name`.
    ///
    /// 0 is unknown, 1 is an ordinary name, 2 or more is a collision (see
    /// [`Self::type_is_ambiguous`]).
    /// How many modules declare `name` in `space`.
    ///
    /// Two spaces are two questions: `[]` is declared once as a TYPE and once
    /// as a CONSTRUCTOR (the same module), and neither count is "2".
    pub fn binding_count(&self, name: &str, space: NameSpace) -> usize {
        self.symbols
            .values()
            .filter(|syms| syms.declared.contains_key(&(name.to_string(), space)))
            .count()
    }

    /// Every binding of `name`, from EVERY module's OWN table.
    ///
    /// The ownership structure is the ONE store: `symbols[m].declared` is what
    /// module `m` declares, so this walks the modules and collects the hits.
    /// Sorted by module id, so the answer does not depend on hash order — the
    /// same program must report the same ambiguity twice.
    pub fn declarations_of<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = &'a NameBinding> + 'a {
        let mut ids: Vec<ModuleId> = self
            .symbols
            .iter()
            .filter(|(_, syms)| {
                syms.declared
                    .contains_key(&(name.to_string(), NameSpace::TyCon))
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.into_iter().filter_map(move |id| {
            self.symbols
                .get(&id)?
                .declared
                .get(&(name.to_string(), NameSpace::TyCon))
        })
    }

    /// Every binding of `name` that `from` can SEE, in IMPORT-GRAPH order.
    ///
    /// A module's OWN declaration comes first and STOPS the descent (Haskell
    /// 2010 §5.5.2 shadowing — the same rule [`Self::collect_routes`] applies);
    /// its imports follow in dependency order, depth-first.
    ///
    /// NOT a flat set sorted by `ModuleId`. That id is the ORDER OF CREATION, so
    /// sorting by it answers whichever module happened to be built first, never
    /// the one the reader names — measured: with `User` importing `Dep` and both
    /// declaring `X`, the flat scan answered `Dep` while `resolve` (which walks
    /// the graph) answered `User`'s own binding.
    pub fn declarations_of_graph<'a>(&'a self, name: &str, from: ModuleId) -> Vec<&'a NameBinding> {
        let mut out: Vec<&'a NameBinding> = Vec::new();
        let mut seen: HashSet<ModuleId> = HashSet::new();
        self.collect_declarations(name, from, &mut seen, &mut out);
        out
    }

    /// Depth-first collection of `name`'s bindings in `m`'s scope.
    fn collect_declarations<'a>(
        &'a self,
        name: &str,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
        out: &mut Vec<&'a NameBinding>,
    ) {
        if !seen.insert(m) {
            return;
        }
        if let Some(b) = self.declared_in(m, name, NameSpace::TyCon) {
            out.push(b);
            return;
        }
        for dep in self.imports_of(m).iter().copied() {
            self.collect_declarations(name, dep, seen, out);
        }
    }

    /// Whether more than one module declares the TYPE `name`.
    ///
    /// GHC reports the collision at every USE (`Ambiguous occurrence`), never at
    /// the declaration, so this is asked by the resolvers rather than by the
    /// registration path.
    pub fn type_is_ambiguous(&self, name: &str) -> bool {
        self.type_bindings(name)
            .filter(|b| b.space == NameSpace::TyCon)
            .count()
            > 1
    }

    /// Every TYPE-space binding of `name`, in registration order.
    pub fn type_bindings<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = &'a NameBinding> + 'a {
        self.declarations_of(name)
            .filter(|b| b.space == NameSpace::TyCon)
    }

    /// The kind a type name resolves to, or `None` when the name is unknown or
    /// AMBIGUOUS.
    ///
    /// An ambiguous name is deliberately not resolved: picking one of two
    /// modules' declarations would be a guess, and GHC's answer is an error at
    /// the use.
    /// The kind a type name resolves to IN `from`'s scope, or `None` when it is
    /// unknown. The FIRST graph-ordered type binding is the answer: a module's
    /// own declaration shadows its imports (§5.5.2).
    pub fn resolve_type_in<'a>(&'a self, name: &'a str, from: ModuleId) -> Option<&'a NameKind> {
        self.declarations_of_graph(name, from)
            .into_iter()
            .find(|b| b.space == NameSpace::TyCon)
            .map(|b| &b.kind)
    }

    pub fn resolve_type<'a>(&'a self, name: &'a str) -> Option<&'a NameKind> {
        let mut type_entries = self
            .declarations_of(name)
            .filter(|b| b.space == NameSpace::TyCon);
        let first = type_entries.next()?;
        if type_entries.next().is_some() {
            return None;
        }
        Some(&first.kind)
    }

    /// How many VISIBLE modules declare `name`.
    pub fn binding_count_in(&self, name: &str, space: NameSpace, from: ModuleId) -> usize {
        self.symbols
            .values()
            .filter(|syms| syms.declared.contains_key(&(name.to_string(), space)))
            .count()
            .max(
                if self
                    .declarations_of_graph(name, from)
                    .iter()
                    .any(|b| b.space == space)
                {
                    1
                } else {
                    0
                },
            )
    }

    /// Whether more than one visible module declares the TYPE `name`.
    pub fn type_is_ambiguous_in(&self, name: &str, from: ModuleId) -> bool {
        self.declarations_of_graph(name, from)
            .into_iter()
            .filter(|b| b.space == NameSpace::TyCon)
            .count()
            > 1
    }

    /// The target of the synonym `name` declares, if `name` is one.
    ///
    /// DERIVED from ownership: [`NameKind::Alias`] carries the target, so the
    /// identity between a synonym and its target is recorded ONCE — in the
    /// binding of the module that declares it. Modules are visited in id order,
    /// so the answer never depends on hash order.
    ///
    /// [`Self::alias_target`] as `from` sees the name.
    pub fn alias_target_in<'a>(&'a self, name: &'a str, from: ModuleId) -> Option<&'a TypeExpr> {
        self.declarations_of_graph(name, from)
            .into_iter()
            .find_map(|b| match &b.kind {
                NameKind::Alias(t) => Some(t),
                _ => None,
            })
    }

    pub fn alias_target<'a>(&'a self, name: &'a str) -> Option<&'a TypeExpr> {
        self.declarations_of(name).find_map(|b| match &b.kind {
            NameKind::Alias(t) => Some(t),
            _ => None,
        })
    }

    /// Whether `name` is declared as a synonym.
    pub fn is_alias(&self, name: &str) -> bool {
        self.alias_target(name).is_some()
    }

    /// Whether `name` is a synonym in the scope of `from` (§5.5.2).
    ///
    /// SCOPED, and it matters here: `instance C String` is illegal only because
    /// the `String` the READER sees is `type String = [Char]`. A module that
    /// declares its own `data String` writes a legal head.
    pub fn is_alias_in(&self, name: &str, from: ModuleId) -> bool {
        self.declarations_of_graph(name, from)
            .into_iter()
            .any(|b| matches!(b.kind, NameKind::Alias(_)))
    }

    /// How many synonyms are declared, over every module: the hop bound for a
    /// synonym walk.
    pub fn alias_count(&self) -> usize {
        self.symbols
            .values()
            .flat_map(|syms| syms.declared.values())
            .filter(|b| matches!(b.kind, NameKind::Alias(_)))
            .count()
    }

    /// The VALUE TYPE a `NameKind::Scalar` declaration denotes, or `None`.
    ///
    /// A scalar declares exactly one fact — the `ValueTy` its name stands for —
    /// so this is that fact and nothing else. Unlifted-ness is NOT a second
    /// answer here: it is asked of the type (`ValueTy::Prim`).
    pub fn scalar_vty(&self, name: &str) -> Option<ValueTy> {
        self.declarations_of(name).find_map(|b| match &b.kind {
            NameKind::Scalar { vty } => Some(vty.clone()),
            _ => None,
        })
    }

    /// The same, for the name READER `from` resolves (§5.5.2).
    ///
    /// SCOPED, because a scalar is ONE module's declaration: `String` is the
    /// `Compiler` module's, but a program may declare its own `data String`, and
    /// then the reader's `String` is that data type.
    pub fn scalar_vty_in(&self, name: &str, from: ModuleId) -> Option<ValueTy> {
        self.declarations_of_graph(name, from)
            .into_iter()
            .find_map(|b| match &b.kind {
                NameKind::Scalar { vty } => Some(vty.clone()),
                _ => None,
            })
    }

    pub fn scalar_names(&self) -> Vec<String> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        let mut out = Vec::new();
        for id in ids {
            if let Some(syms) = self.symbols.get(&id) {
                for ((n, _space), b) in &syms.declared {
                    if matches!(b.kind, NameKind::Scalar { .. }) {
                        out.push(n.clone());
                    }
                }
            }
        }
        out
    }

    /// The INSTANCE `class` has for the type key `ty_key`, as visible FROM
    /// `from`.
    ///
    /// An instance is not a name: it is IMPLICITLY imported with the module that
    /// declares it, and exported the same way — no import list ever mentions
    /// one. GHC 9.10.3 measures both halves:
    ///
    /// * `A` importing `B` (which re-exports a type) and `C` (the class) DOES
    ///   see `C`'s instance — the module carries it;
    /// * `E` importing only the type's module, with `C` never imported, reports
    ///   `No instance for 'MyShow Box'` — an unimported module contributes
    ///   nothing.
    ///
    /// So the walk is the SAME one [`Self::resolve`] uses for names: from this
    /// module, then its imports, transitively. There is no global registry,
    /// because a global one would answer "yes" for a module that never imported
    /// the instance — measured to be wrong above.
    pub fn instance_of(&self, class: &str, ty_key: &str, from: ModuleId) -> Option<&InstanceInfo> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        self.collect_instance(class, ty_key, from, &mut seen)
    }

    /// The module that DECLARES `(class, ty_key)` among `from`'s DEPENDENCIES
    /// (step 2 of the duplicate rule: the own module is checked separately).
    ///
    /// Derived markers are skipped: a `deriving` artefact is generated by the
    /// compiler into the owning module's table and is not a declaration, so two
    /// routes to one derived instance are not a duplicate.
    /// EVERY declaration of `(class, ty_key)` reachable from `from`, one entry
    /// per OWNING module — the same shape [`Self::resolve`] gives for names.
    ///
    /// Instance selection is global (Haskell 2010 §4.3.2), so what matters is
    /// which declarations are VISIBLE, not which module is "current".
    pub fn instance_sources(
        &self,
        class: &str,
        ty_key: &str,
        from: ModuleId,
    ) -> Vec<(ModuleId, &InstanceInfo)> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        let mut out: Vec<(ModuleId, &InstanceInfo)> = Vec::new();
        self.collect_instance_sources(class, ty_key, from, &mut seen, &mut out);
        out
    }

    /// Whether ANY module of this compilation declares `(class, ty_key)`.
    ///
    /// The INSTANCE registry is GLOBAL (Haskell 2010 §4.3.2): `symbols` is one
    /// table for the whole compilation, and an instance is a fact about a TYPE,
    /// not a name a module exports. [`Self::instance_of`] answers a different
    /// question on purpose — which instances the module `from` may USE (§5.5.2
    /// visibility) — and that is the right question for a call site.
    ///
    /// This one is for a body the type checker already SELECTED: its context is
    /// about the CALLER's types, and the module that WROTE the body neither
    /// imports them nor should have to. Measured: `Ix (Tuple2 a b)`'s body at
    /// `a := Idx` demanded `Ix Idx`, declared in the program, and the body was
    /// written in `Data.Ix` — no import edge exists in either direction.
    pub fn any_instance_of(&self, class: &str, ty_key: &str) -> bool {
        self.instance_anywhere(class, ty_key).is_some()
    }

    /// The `(class, HEAD)` instance wherever it is declared.
    ///
    /// INSTANCES ARE GLOBAL (Haskell 2010 §4.3.2: "instance declarations are
    /// not named, nor are they part of a module's export list; they are global
    /// facts"). A module cannot import or hide one, and a body written in
    /// module A selects the same instance when it is inlined into module B.
    ///
    /// MEASURED: `take n xs = … n - 1 …` is written in the Prelude and inlined
    /// into `Main`; asking for `Num Int` with `from = Main` found nothing
    /// because `instance Num Int` is declared in the PRELUDE and the query was a
    /// §5.5.2 VISIBILITY question. It is not one: the instance is a fact about
    /// `Int`.
    ///
    /// Deterministic when a class/head pair is declared twice (which §4.3.2
    /// makes a program error): the LOWEST module id wins, so the answer cannot
    /// vary between runs.
    pub fn instance_anywhere(&self, class: &str, ty_key: &str) -> Option<&InstanceInfo> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter().find_map(|id| {
            self.symbols
                .get(&id)?
                .instances
                .get(class)
                .and_then(|by_ty| by_ty.get(ty_key))
        })
    }

    fn collect_instance_sources<'a>(
        &'a self,
        class: &str,
        ty_key: &str,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
        out: &mut Vec<(ModuleId, &'a InstanceInfo)>,
    ) {
        if !seen.insert(m) {
            return;
        }
        if let Some(found) = self
            .symbols
            .get(&m)
            .and_then(|syms| syms.instances.get(&class.to_string()))
            .and_then(|by_ty| by_ty.get(ty_key))
        {
            out.push((m, found));
        }
        for dep in self.imports_of(m).iter().copied() {
            self.collect_instance_sources(class, ty_key, dep, seen, out);
        }
    }

    pub fn instance_owner_in_deps(
        &self,
        class: &str,
        ty_key: &str,
        from: ModuleId,
    ) -> Option<ModuleId> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        seen.insert(from);
        for dep in self.imports_of(from).iter().copied() {
            if let Some(owner) = self.collect_declared_owner(class, ty_key, dep, &mut seen) {
                return Some(owner);
            }
        }
        None
    }

    fn collect_declared_owner(
        &self,
        class: &str,
        ty_key: &str,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
    ) -> Option<ModuleId> {
        if !seen.insert(m) {
            return None;
        }
        if let Some(found) = self
            .symbols
            .get(&m)
            .and_then(|syms| syms.instances.get(class))
            .and_then(|by_ty| by_ty.get(ty_key))
        {
            // A derived marker carries no body and is an artefact, not a
            // declaration.
            if !found.methods.is_empty() || !found.primitive {
                return Some(m);
            }
        }
        for dep in self.imports_of(m).iter().copied() {
            if let Some(owner) = self.collect_declared_owner(class, ty_key, dep, seen) {
                return Some(owner);
            }
        }
        None
    }

    /// The module that OWNS the declaration of `(class, ty_key)` reachable from
    /// `from`, searched the same way [`Self::instance_of`] searches.
    ///
    /// Needed to tell a RE-registration (the same module processing one
    /// declaration twice) from a DUPLICATE (two modules declaring the same
    /// `(class, type)`, which Haskell 2010 §4.3.2 forbids because instance
    /// selection is global and `Prelude` is always in scope).
    pub fn instance_owner(&self, class: &str, ty_key: &str, from: ModuleId) -> Option<ModuleId> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        self.collect_instance_owner(class, ty_key, from, &mut seen)
    }

    fn collect_instance_owner(
        &self,
        class: &str,
        ty_key: &str,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
    ) -> Option<ModuleId> {
        if !seen.insert(m) {
            return None;
        }
        if self
            .symbols
            .get(&m)
            .and_then(|syms| syms.instances.get(class))
            .and_then(|by_ty| by_ty.get(ty_key))
            .is_some()
        {
            return Some(m);
        }
        for dep in self.imports_of(m).iter().copied() {
            if let Some(owner) = self.collect_instance_owner(class, ty_key, dep, seen) {
                return Some(owner);
            }
        }
        None
    }

    fn collect_instance<'a>(
        &'a self,
        class: &str,
        ty_key: &str,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
    ) -> Option<&'a InstanceInfo> {
        if !seen.insert(m) {
            return None;
        }
        if let Some(found) = self
            .symbols
            .get(&m)
            .and_then(|syms| syms.instances.get(class))
            .and_then(|by_ty| by_ty.get(ty_key))
        {
            return Some(found);
        }
        for dep in self.imports_of(m).iter().copied() {
            if let Some(found) = self.collect_instance(class, ty_key, dep, seen) {
                return Some(found);
            }
        }
        None
    }

    /// Every instance of `class` visible FROM `from`, `(ty_key, info)`.
    ///
    /// The same chain walk as [`Self::instance_of`], collecting rather than
    /// stopping at the first hit. One instance declared by one module is one
    /// entry even when several routes reach that module.
    pub fn instances_of(&self, class: &str, from: ModuleId) -> Vec<(String, InstanceInfo)> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        let mut out: Vec<(String, InstanceInfo)> = Vec::new();
        self.collect_instances(class, from, &mut seen, &mut out);
        out
    }

    fn collect_instances(
        &self,
        class: &str,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
        out: &mut Vec<(String, InstanceInfo)>,
    ) {
        if !seen.insert(m) {
            return;
        }
        if let Some(by_ty) = self
            .symbols
            .get(&m)
            .and_then(|syms| syms.instances.get(class))
        {
            for (k, v) in by_ty {
                if !out.iter().any(|(existing, _)| existing == k) {
                    out.push((k.clone(), v.clone()));
                }
            }
        }
        for dep in self.imports_of(m).iter().copied() {
            self.collect_instances(class, dep, seen, out);
        }
    }

    /// The class names with at least one instance visible from `from`.
    pub fn instance_classes(&self, from: ModuleId) -> Vec<String> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        let mut out: Vec<String> = Vec::new();
        self.collect_instance_classes(from, &mut seen, &mut out);
        out
    }

    fn collect_instance_classes(
        &self,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
        out: &mut Vec<String>,
    ) {
        if !seen.insert(m) {
            return;
        }
        if let Some(syms) = self.symbols.get(&m) {
            for c in syms.instances.keys() {
                if !out.contains(c) {
                    out.push(c.clone());
                }
            }
        }
        for dep in self.imports_of(m).iter().copied() {
            self.collect_instance_classes(dep, seen, out);
        }
    }

    /// The NEWTYPE `name` declares, from whichever module declares it.
    ///
    /// DERIVED from ownership: [`NameKind::Newtype`] carries the whole
    /// [`NewtypeInfo`], so the `newtypes` map was the same fact twice
    /// (measured: all 3 entries matched their `NameKind`).
    ///
    /// A NEWTYPE is a nominal type, so this is a NAME query, not a visibility
    /// one: two modules may declare different types under one spelling, and the
    /// caller that needs to know WHICH asks [`Self::resolve`] from its own
    /// module.
    pub fn newtype_info<'a>(&'a self, name: &'a str) -> Option<&'a NewtypeInfo> {
        self.declarations_of(name).find_map(|b| match &b.kind {
            NameKind::Newtype(info) => Some(info),
            _ => None,
        })
    }

    /// [`Self::newtype_info`] as the module `from` SEES the name.
    ///
    /// The plain version scans every module that declares `name` and answers the
    /// first in MODULE-ID order, which is creation order — so with the Prelude's
    /// `newtype …` and a user module's declaration of the same name, it answered
    /// the PRELUDE's for a program that wrote its own.
    pub fn newtype_info_from<'a>(&'a self, name: &str, from: ModuleId) -> Option<&'a NewtypeInfo> {
        self.declarations_of_graph(name, from)
            .into_iter()
            .find_map(|b| match &b.kind {
                NameKind::Newtype(info) => Some(info),
                _ => None,
            })
    }

    /// The constructor's field type, resolved through the module `from`'s scope.
    ///
    /// [`Self::newtype_field_vty`] asks a flat name scan, so with a user
    /// declaration of the same name it can answer the Prelude's shape instead of
    /// the program's. A constructor belongs to the declaration that DECLARES it,
    /// which is what §5.5.2's shadowing decides — the same rule the reader's
    /// scope applies to every other name.
    pub fn newtype_field_vty_from(
        &self,
        name: &str,
        args: &[ValueTy],
        from: ModuleId,
    ) -> Option<ValueTy> {
        let info = self.newtype_info_from(name, from)?;
        let mut bound: Vec<ValueTy> = Vec::with_capacity(info.tyvars.len());
        for (i, _) in info.tyvars.iter().enumerate() {
            bound.push(args.get(i).cloned().unwrap_or(ValueTy::Var((i + 1) as u32)));
        }
        Some(substitute_tyvars_in(
            &info.target,
            &info.tyvars,
            &bound,
            self,
            info.owner,
        ))
    }

    /// The TYPE a constructor builds, and the module that declares it.
    pub fn constructor_owner_of(&self, name: &str, from: ModuleId) -> Option<(String, ModuleId)> {
        match self.resolve(name, NameSpace::Con, from) {
            Resolution::Declared(b) => match &b.kind {
                NameKind::Constructor { of, .. } => Some((of.clone(), b.module)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The TYPE a constructor builds, as visible from `from`.
    pub fn constructor_owner(&self, name: &str, from: ModuleId) -> Option<String> {
        match self.resolve(name, NameSpace::Con, from) {
            Resolution::Declared(b) => match &b.kind {
                // ONLY `Constructor` marks a constructor. A `data Tuple2 = Tuple2`
                // is the TYPE, and its single constructor shares the spelling —
                // treating that as a constructor made `EqConfig` resolve to
                // itself instead of its shape.
                NameKind::Constructor { of, .. } => Some(of.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `name` is a HANDLE — a declaration with no constructor, whose
    /// values exist only through compiler-supplied primitives (`World`,
    /// `STRef s a`, the io-stream handles).
    ///
    /// The question is asked directly of the declaration, not inferred from
    /// `data_of` answering `None`: a CONTAINER also has no `DataInfo`, and
    /// treating "no shape" as "a handle" was exactly the conflation that gave
    /// `Array`/`FixedBuffer` no derived instances.
    pub fn is_handle(&self, name: &str, from: ModuleId) -> bool {
        matches!(
            self.resolve(name, NameSpace::TyCon, from),
            Resolution::Declared(b) if matches!(b.kind, NameKind::Handle { .. })
        )
    }

    /// Whether `name` is a declared CONSTRUCTOR, as visible from `from`.
    pub fn is_constructor(&self, name: &str, from: ModuleId) -> bool {
        matches!(
            self.resolve(name, NameSpace::Con, from),
            Resolution::Declared(b) if matches!(b.kind, NameKind::Constructor { .. })
        )
    }

    /// Whether `name` is itself a declared TYPE, as visible from `from`.
    ///
    /// Distinct from "has a shape": a CONSTRUCTOR answers `data_of` with its
    /// OWNER's shape, so a caller asking this question must look at the
    /// declaration's kind, not at the shape it resolves to.
    pub fn is_declared_type(&self, name: &str, from: ModuleId) -> bool {
        match self.resolve(name, NameSpace::TyCon, from) {
            Resolution::Declared(b) => matches!(
                b.kind,
                NameKind::Sum { .. }
                    | NameKind::Handle { .. }
                    | NameKind::Container { .. }
                    | NameKind::Newtype(_)
                    | NameKind::Alias(_)
                    | NameKind::Class(_)
            ),
            _ => false,
        }
    }

    /// Whether `name` is declared as a newtype.
    pub fn is_newtype(&self, name: &str) -> bool {
        self.newtype_info(name).is_some()
    }

    /// Every declared DATA TYPE shape, `(name, info)`, in module order.
    ///
    /// CONSTRUCTORS are excluded: a constructor names its owner, it is not a
    /// type with a shape of its own. Scans ("which type has field `x`") ask
    /// this; a lookup by name asks [`Self::data_of`], which follows a
    /// constructor to its owner.
    pub fn data_entries(&self) -> Vec<(String, DataInfo)> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        let mut out = Vec::new();
        for id in ids {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            for ((n, _space), b) in &syms.declared {
                let data = match &b.kind {
                    NameKind::Sum { data, .. } => data,
                    _ => continue,
                };
                out.push((n.clone(), data.clone()));
            }
        }
        out
    }

    /// The modules whose declarations `from` can see: itself and, transitively,
    /// everything it imports.
    ///
    /// This is the SCOPE of a name query — the same set [`Self::resolve`] walks
    /// — returned as ids so a SCAN ("which type has field `x`") consults exactly
    /// the modules the reader can name. Scanning every module in the registry
    /// instead is the shared table in disguise: it answers with a declaration
    /// the reader never imported, which made two unrelated modules' records look
    /// ambiguous to a third that imported neither.
    ///
    /// Sorted by id, which is allocation order, so a scan's result does not
    /// depend on hash iteration order.
    pub fn visible_modules(&self, from: ModuleId) -> Vec<ModuleId> {
        let mut seen: HashSet<ModuleId> = HashSet::new();
        let mut order: Vec<ModuleId> = Vec::new();
        self.collect_visible(from, &mut seen, &mut order);
        order
    }

    /// Depth-first collection of the visible modules in POST-ORDER: a module's
    /// imports come before the module itself, `seen` guarding a cycle.
    ///
    /// POST-order, not pre-order, and no sort by `ModuleId`. The order is a fact
    /// about the IMPORT GRAPH — a dependency precedes its dependent — and the
    /// reader is therefore the LAST entry. Several consumers fold with
    /// last-wins to give the reader's OWN declaration precedence
    /// (a fold with last-wins gives its own definition precedence), and that
    /// used to hold only by the
    /// accident that a module is created after the modules it imports, so
    /// `sort_unstable` happened to put it last. Sorting by id is a statement
    /// about creation order, which is exactly what the semantics do not mean.
    fn collect_visible(
        &self,
        m: ModuleId,
        seen: &mut HashSet<ModuleId>,
        order: &mut Vec<ModuleId>,
    ) {
        if !seen.insert(m) {
            return;
        }
        for dep in self.imports_of(m).iter().copied() {
            self.collect_visible(dep, seen, order);
        }
        order.push(m);
    }

    /// Every declared DATA TYPE shape `(name, info)` that `from` can see.
    ///
    /// CONSTRUCTORS are excluded: a constructor names its owner, it is not a
    /// type with a shape of its own. Scans ("which type has field `x`") ask
    /// this; a lookup by name asks [`Self::data_of`], which follows a
    /// constructor to its owner.
    /// Every declared `data` type `from` can see, each with the module that
    /// DECLARES it.
    ///
    /// The module is part of the entry, not context the caller may drop: two
    /// modules can declare the SAME name (`data Maybe = MyM Double` beside the
    /// prelude's), and a name alone cannot say which one a caller means. Every
    /// question about a type — its arity, its constructors, its payload — is a
    /// question about ONE declaration, so a flat `(name, DataInfo)` list makes
    /// the two indistinguishable and invites the reader to pick by position.
    pub fn data_entries_from_module(&self, from: ModuleId) -> Vec<(String, DataInfo, ModuleId)> {
        let mut out = Vec::new();
        for id in self.visible_modules(from) {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            let mut names: Vec<&(String, NameSpace)> = syms.declared.keys().collect();
            names.sort();
            for key in names {
                let n = &key.0;
                let data = match &syms.declared[key].kind {
                    NameKind::Sum { data, .. } => data,
                    _ => continue,
                };
                out.push((n.clone(), data.clone(), id));
            }
        }
        out
    }

    pub fn data_entries_from(&self, from: ModuleId) -> Vec<(String, DataInfo)> {
        let mut out = Vec::new();
        for id in self.visible_modules(from) {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            let mut names: Vec<&(String, NameSpace)> = syms.declared.keys().collect();
            names.sort();
            for key in names {
                let n = &key.0;
                let data = match &syms.declared[key].kind {
                    NameKind::Sum { data, .. } => data,
                    _ => continue,
                };
                out.push((n.clone(), data.clone()));
            }
        }
        out
    }

    /// Every declared newtype `(name, info)` that `from` can see.
    pub fn newtype_entries_from(
        &self,
        from: ModuleId,
    ) -> impl Iterator<Item = (String, &NewtypeInfo)> {
        self.visible_modules(from).into_iter().flat_map(move |id| {
            self.symbols
                .get(&id)
                .into_iter()
                .flat_map(|syms| syms.declared.iter())
                .filter_map(|((n, _space), b)| match &b.kind {
                    NameKind::Newtype(info) => Some((n.clone(), info)),
                    _ => None,
                })
        })
    }

    /// Every declared newtype, `(name, info)`, in module order.
    pub fn newtype_entries(&self) -> impl Iterator<Item = (String, &NewtypeInfo)> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter().flat_map(move |id| {
            self.symbols
                .get(&id)
                .into_iter()
                .flat_map(|syms| syms.declared.iter())
                .filter_map(|((n, _space), b)| match &b.kind {
                    NameKind::Newtype(info) => Some((n.clone(), info)),
                    _ => None,
                })
        })
    }

    /// The scalar properties `name` declares IN `from`'s scope.
    ///
    /// What `name` denotes IN `from`'s scope: scalar, synonym, newtype, type
    /// constructor, or a type variable.
    ///
    /// The scoped counterpart of [`Self::type_entry`], and the one a resolver
    /// should ask: every branch below consults a name query, and each must see
    /// the declaration the READER names.
    pub fn type_entry_in(&self, name: &str, from: ModuleId) -> Option<TypeEntry> {
        // `(->)` is a type constructor of kind `* -> * -> *` (Haskell 2010
        // §4.1.2 `gtycon`), not a declared type; nameable only as a spelling.
        if name == "(->)" {
            return Some(TypeEntry::TypeCtor { arity: 2 });
        }
        if let Some(vty) = self.scalar_vty_in(name, from) {
            return Some(TypeEntry::Scalar(vty));
        }
        match self.resolve_type_in(name, from) {
            Some(NameKind::Alias(_)) => {
                // A synonym denotes whatever its FINAL target denotes: a chain
                // `type A = B; type B = [Int]` is one synonym of `[Int]`. The
                // walk is bounded by the synonym count, so a (rejected) cycle
                // terminates, and a target that is not a type denotes nothing.
                let mut target = self.alias_target_in(name, from)?.clone();
                let mut hops = 0usize;
                while let TypeExpr::TName(n) = &target {
                    if !self.is_alias_in(n, from) {
                        break;
                    }
                    hops += 1;
                    if hops > self.alias_count() {
                        return None;
                    }
                    target = self.alias_target_in(n, from)?.clone();
                }
                return match &target {
                    TypeExpr::TName(n) => match self.type_entry_in(n, from)? {
                        TypeEntry::Variable | TypeEntry::Alias(_) => None,
                        _ => Some(TypeEntry::Alias(n.clone())),
                    },
                    other => Some(TypeEntry::Alias(self.type_expr_spelling(other))),
                };
            }
            Some(NameKind::Newtype(_)) => return Some(TypeEntry::Newtype),
            _ => {}
        }
        if let Some(arity) = self.type_ctor_arity_in(name, from) {
            return Some(TypeEntry::TypeCtor { arity });
        }
        if name.chars().next().is_some_and(char::is_lowercase) {
            return Some(TypeEntry::Variable);
        }
        None
    }

    pub fn type_entry(&self, name: &str) -> Option<TypeEntry> {
        if name == "(->)" {
            return Some(TypeEntry::TypeCtor { arity: 2 });
        }
        if let Some(vty) = self.scalar_vty(name) {
            return Some(TypeEntry::Scalar(vty));
        }
        if self.is_alias(name) {
            // A synonym denotes whatever its FINAL target denotes; a chain that
            // loops (or ends at a name that is not a type) denotes nothing.
            // The walk is bounded by the alias count, so a cycle terminates.
            let target = self.alias_final_expr(name)?;
            return match target {
                TypeExpr::TName(n) => match self.type_entry(n)? {
                    TypeEntry::Variable | TypeEntry::Alias(_) => None,
                    _ => Some(TypeEntry::Alias(n.clone())),
                },
                // A compound target (`Box Int`) is a type in its own right;
                // its kind and value type are answered from the expression.
                other => Some(TypeEntry::Alias(self.type_expr_spelling(other))),
            };
        }
        if self.is_newtype(name) {
            return Some(TypeEntry::Newtype);
        }
        if let Some(arity) = self.type_ctor_arity(name) {
            return Some(TypeEntry::TypeCtor { arity });
        }
        if name.chars().next().is_some_and(char::is_lowercase) {
            return Some(TypeEntry::Variable);
        }
        None
    }

    /// The target a synonym CHAIN ends at, following bare-name links only.
    ///
    /// `type A = B; type B = Tuple2 Int Int` resolves `A` to `Tuple2 Int Int`; a
    /// chain that loops is a cycle and yields `None`. The hop limit is the
    /// alias count, so the walk always terminates.
    fn alias_final_expr<'a>(&'a self, name: &'a str) -> Option<&'a TypeExpr> {
        let mut cur = name;
        let mut hops = 0usize;
        loop {
            let target = self.alias_target(cur)?;
            hops += 1;
            if hops > self.alias_count() {
                return None;
            }
            match target {
                TypeExpr::TName(n) if self.is_alias(n) => cur = n,
                other => return Some(other),
            }
        }
    }

    /// Expand a synonym used as an application HEAD: `type L = List` makes
    /// `L Int` mean `List Int`, and `type F = Tuple2 Int` makes `F Bool` mean
    /// `Tuple2 Int Bool`.
    ///
    /// Haskell 2010 §4.1.2 puts no kind restriction on a `type` right-hand
    /// side, and a synonym's kind is its TARGET's kind — GHC 9.10.3 accepts
    /// `type B = []` and then `B Int` (`[Int]`). The declaration check therefore
    /// allows an unsaturated target, and this expansion is what keeps every
    /// application of such an alias equivalent to the target it names.
    ///
    /// `None` when `head` is not a synonym, is a CYCLIC synonym (already
    /// rejected at declaration; expansion would not terminate), or names a
    /// kind-`*` target (a function type, whose application the kind check
    /// rejects). The walk consumes one alias per step and is bounded by the
    /// alias count, so it always terminates.
    pub(crate) fn expand_alias_application(
        &self,
        head: &str,
        args: &[TypeExpr],
    ) -> Option<(String, Vec<TypeExpr>)> {
        if !self.is_alias(head) {
            return None;
        }
        if self.alias_is_cyclic(head) {
            return None;
        }
        let mut args: Vec<TypeExpr> = args.to_vec();
        let mut cur = head;
        for _ in 0..=self.alias_count() {
            match self.alias_target(cur)? {
                TypeExpr::TName(n) => {
                    // `alias_final_expr` semantics: follow bare-name links, so a
                    // chain costs one step per link and no recursion.
                    if !self.is_alias(n) {
                        return Some((n.clone(), args));
                    }
                    cur = n;
                }
                TypeExpr::TApp(h, targs) => {
                    // Splice the target's own arguments ahead of the ones the
                    // application supplies: `Tuple2 Int` applied to `Bool` is
                    // `Tuple2 Int Bool`.
                    let mut all: Vec<TypeExpr> = targs.clone();
                    all.extend(args);
                    if !self.is_alias(h) {
                        return Some((h.clone(), all));
                    }
                    args = all;
                    cur = h;
                }
                // A function type (`type F = Int -> Int`) has kind `*`, so it
                // is not a constructor; there is nothing to expand.
                _ => return None,
            }
        }
        None
    }

    /// The application an expression denotes with a synonym HEAD expanded:
    /// `L Int` → `(crate::types::ty::LIST_TY, [Int])`, `F Bool` → `("Tuple2", [Int, Bool])`.
    ///
    /// Every converter ([`Self::type_expr_kind`], [`Self::vty_of_expr_at`], and
    /// the inference converters) goes through this, so a synonym head can never
    /// denote a nominal `Con("L", …)` that no signature or value agrees with.
    pub(crate) fn expand_alias_head(
        &self,
        head: &str,
        args: Vec<TypeExpr>,
    ) -> (String, Vec<TypeExpr>) {
        match self.expand_alias_application(head, &args) {
            Some(expanded) => expanded,
            None => (head.to_string(), args),
        }
    }

    /// One step of synonym expansion on a type EXPRESSION: a synonym NAME
    /// becomes its final target, and a synonym HEAD becomes the target's head
    /// with the target's own arguments spliced in front.
    ///
    /// This is the expression-side counterpart of [`Self::expand_alias_head`]:
    /// a synonym is TRANSPARENT (Haskell 2010 §4.1.2, GHC's
    /// `expandSynTyConApp`), so a consumer that inspects the SHAPE of a type —
    /// the FFI classifier, which asks whether a parameter is a signal channel —
    /// must see the target, not the alias spelling. A cyclic synonym, a
    /// kind-`*` target (a function type) and a non-synonym come back unchanged;
    /// the caller's own rules then reject the malformed case.
    pub(crate) fn expand_alias_expr(&self, te: &TypeExpr) -> TypeExpr {
        self.expand_alias_expr_at(te, 0)
    }

    /// [`Self::expand_alias_expr`] with a structural depth bound, so a
    /// (rejected, but defensively handled) cyclic synonym cannot recurse
    /// forever.
    fn expand_alias_expr_at(&self, te: &TypeExpr, depth: usize) -> TypeExpr {
        if depth > MAX_VALUE_RESOLVE_DEPTH {
            return te.clone();
        }
        let deep = |t: &TypeExpr| self.expand_alias_expr_at(t, depth + 1);
        match te {
            TypeExpr::TName(_) => self.expand_alias_name_at(te, depth),
            TypeExpr::TApp(head, args) => {
                let args: Vec<TypeExpr> = args.iter().map(deep).collect();
                let (head, all) = self.expand_alias_head(head, args);
                let all: Vec<TypeExpr> = all.iter().map(deep).collect();
                // The target's own head may be a synonym (`type A = B;
                // type B = List`), so the expansion repeats at the new head.
                if self.is_alias(&head) && depth < MAX_VALUE_RESOLVE_DEPTH {
                    return self.expand_alias_expr_at(&TypeExpr::TApp(head, all), depth + 1);
                }
                TypeExpr::TApp(head, all)
            }
            TypeExpr::TUnboxedTuple1(a) => TypeExpr::TUnboxedTuple1(Box::new(deep(a))),
            TypeExpr::TUnboxedTuple2(a, b) => {
                TypeExpr::TUnboxedTuple2(Box::new(deep(a)), Box::new(deep(b)))
            }
            TypeExpr::TUnboxedTuple3(a, b, c) => {
                TypeExpr::TUnboxedTuple3(Box::new(deep(a)), Box::new(deep(b)), Box::new(deep(c)))
            }
            TypeExpr::TFunc(args, ret) => {
                TypeExpr::TFunc(args.iter().map(deep).collect(), Box::new(deep(ret)))
            }
            TypeExpr::TForall(bound, inner) => {
                TypeExpr::TForall(bound.clone(), Box::new(deep(inner)))
            }
            TypeExpr::TConstrained(cs, inner) => {
                TypeExpr::TConstrained(cs.clone(), Box::new(deep(inner)))
            }
        }
    }

    /// A bare NAME's expansion, recursing into the target's structure: a
    /// synonym of `Box Int` yields that application (with its arguments
    /// expanded in turn), a synonym of a bare name yields the final name.
    fn expand_alias_name_at(&self, te: &TypeExpr, depth: usize) -> TypeExpr {
        let TypeExpr::TName(n) = te else {
            return te.clone();
        };
        if !self.is_alias(n) || self.alias_is_cyclic(n) {
            return te.clone();
        }
        match self.alias_final_expr(n) {
            Some(TypeExpr::TName(final_name)) => TypeExpr::TName(final_name.clone()),
            Some(target) => self.expand_alias_expr_at(target, depth + 1),
            None => te.clone(),
        }
    }

    /// Whether `name`'s synonym expansion reaches `name` again — a cyclic
    /// synonym (`type A = B; type B = A`, `type A = Box A`), which denotes no
    /// type.
    fn alias_is_cyclic(&self, name: &str) -> bool {
        self.alias_cyclic_from(name, &mut HashSet::new(), &mut HashSet::new(), 0)
    }

    /// [`Self::alias_is_cyclic`] with an explicit DFS path (`visiting`) and a
    /// memo of names already PROVEN acyclic (`safe`).
    ///
    /// The memo keeps a diamond-shaped graph (`type T0 = Tuple2 T1 T1`, …) linear
    /// instead of exponential. The path guard keeps detection exact: a name
    /// reached twice on one path is the cycle. Both sets are bounded by the
    /// alias count, so the search always terminates.
    fn alias_cyclic_from(
        &self,
        name: &str,
        visiting: &mut HashSet<String>,
        safe: &mut HashSet<String>,
        depth: usize,
    ) -> bool {
        if safe.contains(name) {
            return false;
        }
        if depth > self.alias_count() {
            return true;
        }
        if !visiting.insert(name.to_string()) {
            return true;
        }
        let cyclic = match self.alias_target(name) {
            Some(target) => {
                // Only FREE names can be a synonym link: a `forall`/context
                // binder shadows any alias of the same spelling.
                let mut mentioned: Vec<String> = Vec::new();
                free_type_names(target, &mut Vec::new(), &mut mentioned);
                mentioned
                    .iter()
                    .any(|n| self.alias_cyclic_from(n, visiting, safe, depth + 1))
            }
            None => false,
        };
        visiting.remove(name);
        if !cyclic {
            safe.insert(name.to_string());
        }
        cyclic
    }

    /// Whether `name` denotes a TYPE: a registry entry that is not a type
    /// variable. This is the ONE declaration predicate.
    ///
    /// A lowercase name is a type variable by Haskell 2010's lexical rules, so
    /// it is NOT a declared type even though the registry recognizes it as a
    /// well-formed variable name; an undeclared uppercase name is simply not a
    /// type at all.
    pub fn is_type_name(&self, name: &str) -> bool {
        self.type_entry(name).is_some_and(|e| e.is_type())
    }

    /// Validate FORALL POSITIONS (GHC's default `NoImpredicativeTypes`):
    /// a `forall` is legal at a type's root, along an arrow spine, and as a
    /// synonym target; it is ILLEGAL under a type-constructor application's
    /// argument (`[forall a. a -> a]`, `Maybe (forall a. ...)`, a tuple
    /// component). Aliases are expanded first, so `type Id = forall a. a -> a;
    /// xs :: [Id]` is rejected while `f :: Id -> Int` is accepted.
    ///
    /// `allow` is true at root/arrow-spine positions and false inside a type
    /// constructor argument (where nested arrows keep it false).
    pub(crate) fn check_forall_positions(
        &self,
        te: &TypeExpr,
        allow: bool,
        from: ModuleId,
        span: Span,
    ) -> Result<(), CompileError> {
        match te {
            TypeExpr::TName(n) => {
                // A synonym whose target is (or contains at its root) a forall
                // is subject to the position rule at the use site.
                if let Some(target) = self.alias_target_in(n, from) {
                    let target = target.clone();
                    return self.check_forall_positions(&target, allow, from, span);
                }
                Ok(())
            }
            TypeExpr::TApp(head, args) => {
                let (head, args) = self.expand_alias_head(head, args.clone());
                // A synonym head may expand to a forall (`type F = forall ...`),
                // which is not a constructor application at all.
                if let Some(target) = self.alias_target_in(&head, from) {
                    if matches!(target, TypeExpr::TForall(..)) {
                        return self.check_forall_positions(&target.clone(), allow, from, span);
                    }
                }
                for a in &args {
                    // An argument position of a type constructor is NOT a
                    // forall position, and nested arrows inside it keep that.
                    self.check_forall_positions(a, false, from, span)?;
                }
                Ok(())
            }
            TypeExpr::TFunc(args, ret) => {
                for a in args {
                    self.check_forall_positions(a, allow, from, span)?;
                }
                self.check_forall_positions(ret, allow, from, span)
            }
            TypeExpr::TForall(_, inner) => {
                if !allow {
                    return Err(CompileError::Type {
                        msg: format!(
                            "Illegal polymorphic type: `{}` — a forall may not appear under a \
                             type constructor application (GHC: perhaps you intended to use \
                             ImpredicativeTypes)",
                            self.type_expr_spelling(te)
                        ),
                        span,
                    });
                }
                // Inside the forall, the body is again at the root/spine of
                // its own type: its arrow arguments may be foralls
                // (`forall a. (forall b. b -> b) -> a -> a`), but a constructor
                // application's argument still may not.
                self.check_forall_positions(inner, true, from, span)
            }
            TypeExpr::TConstrained(_, inner) => {
                self.check_forall_positions(inner, allow, from, span)
            }
            TypeExpr::TUnboxedTuple1(a) => self.check_forall_positions(a, false, from, span),
            TypeExpr::TUnboxedTuple2(a, b) => {
                self.check_forall_positions(a, false, from, span)?;
                self.check_forall_positions(b, false, from, span)
            }
            TypeExpr::TUnboxedTuple3(a, b, c) => {
                self.check_forall_positions(a, false, from, span)?;
                self.check_forall_positions(b, false, from, span)?;
                self.check_forall_positions(c, false, from, span)
            }
        }
    }

    /// Expand an INSTANCE HEAD through synonyms and re-derive its registry key.
    ///
    /// A synonym is transparent in an instance head exactly as it is in a
    /// signature — `type B = List; instance Functor B` is GHC's
    /// `instance Functor []` — so the entry must be keyed by the type the head
    /// EXPANDS to. Returns the expanded `(head, key, bound head args)`.
    fn expand_instance_head(
        &self,
        head: &TypeExpr,
        ty: &str,
        head_args: &[String],
    ) -> (TypeExpr, String, Vec<String>) {
        let expanded = self.expand_alias_expr(head);
        if &expanded == head {
            return (head.clone(), ty.to_string(), head_args.to_vec());
        }
        let (key, args) = crate::parser::instance_head_key(&expanded);
        (expanded, key, args)
    }

    /// Whether `name` is a type VARIABLE: a lowercase name that no declaration
    /// shadows (Haskell 2010 §3.1).
    pub fn is_type_variable(&self, name: &str) -> bool {
        matches!(self.type_entry(name), Some(TypeEntry::Variable))
    }

    /// Whether a synonym's target expands (possibly through a chain) to a
    /// `forall` type. Used by signature conversion to expand a root synonym
    /// BEFORE the outer-prefix split, so `type Id = forall a. a -> a; f :: Id`
    /// yields the same scheme as the spelled-out signature.
    pub fn alias_expands_to_forall(&self, name: &str, from: ModuleId) -> Option<TypeExpr> {
        if !self.is_alias_in(name, from) {
            return None;
        }
        if self.alias_is_cyclic(name) {
            return None;
        }
        let target = self.alias_final_expr_in(name, from)?;
        if matches!(target, TypeExpr::TForall(..)) {
            Some(target)
        } else {
            None
        }
    }

    /// The final target of a synonym chain, in `from`'s scope.
    fn alias_final_expr_in(&self, name: &str, from: ModuleId) -> Option<TypeExpr> {
        let mut cur: String = name.to_string();
        let mut hops = 0usize;
        loop {
            let target = self.alias_target_in(&cur, from)?.clone();
            hops += 1;
            if hops > self.alias_count() {
                return None;
            }
            match target {
                TypeExpr::TName(n) if self.is_alias_in(&n, from) => cur = n,
                other => return Some(other),
            }
        }
    }

    /// The type-argument arity of a declared type constructor (builtin
    /// container, builtin data shape, `data`, or abstract type). `None` when
    /// `name` is not a constructor.
    /// The type-constructor arity `name` has IN `from`'s scope.
    ///
    /// Scoped, because the answer belongs to ONE declaration: with
    /// `data Maybe = MyM Double` in a program, the reader's `Maybe` is arity 0
    /// while the PRELUDE's — which the flat registry-wide scan found first, by
    /// order of creation — is arity 1. Answering 1 typed `Just 1.0` against a
    /// one-parameter type the program never declared.
    pub fn type_ctor_arity_in(&self, name: &str, from: ModuleId) -> Option<usize> {
        // THE AMBIGUITY IS THE ANSWER.
        //
        // Two visible declarations of one spelling is `Ambiguous occurrence`
        // (Haskell 2010 §5.5.2), which GHC reports AT THE USE — so no single
        // arity is right and answering one silently is how a user
        // `data Tuple2 = MyPair Double` gave the Prelude's own `Tuple2` an arity
        // of 0 (MEASURED: `arity_in(Eval) = Some(0)` for the `(st, a)` inside
        // `Monad ST`, whose section was written in another module).
        //
        // `None` here means "this scope cannot answer", which is exactly what a
        // caller needs to know to look somewhere else (the declaration that
        // OWNS the thing it is resolving).
        let visible = self.declarations_of_graph(name, from);
        let declared: Vec<usize> = visible.into_iter().filter_map(|b| b.kind.arity()).collect();
        if declared.len() > 1 {
            return None;
        }
        if let Some(arity) = declared.first().copied() {
            return Some(arity);
        }
        // A newtype's arity is its parameter list, and a monomorphic one takes
        // none — the same 0 default a `data` declaration gets.
        if let Some(info) = self.newtype_of(name, from) {
            return Some(info.arity());
        }
        // A monomorphic declaration (`data Point`, `data World`) has arity 0.
        self.declarations_of_graph(name, from)
            .into_iter()
            .any(|b| {
                matches!(
                    b.kind,
                    NameKind::Sum { .. } | NameKind::Handle { .. } | NameKind::Container { .. }
                )
            })
            .then_some(0)
    }

    pub fn type_ctor_arity(&self, name: &str) -> Option<usize> {
        if let Some(arity) = self.declarations_of(name).find_map(|b| b.kind.arity()) {
            return Some(arity);
        }
        if let Some(info) = self.newtype_info(name) {
            return Some(info.arity());
        }
        self.declarations_of(name)
            .any(|b| {
                matches!(
                    b.kind,
                    NameKind::Sum { .. } | NameKind::Handle { .. } | NameKind::Container { .. }
                )
            })
            .then_some(0)
    }

    /// The KIND of a type-level name — the ONE place that answers "what is
    /// this name's kind".
    ///
    /// The answer is a pure PROJECTION of [`Self::type_ctor_arity`] — the one
    /// arity answer — never a second table of names and never a second guess:
    ///
    /// | registry entry | kind |
    /// |---|---|
    /// | scalar (`Int`, `Double`, `Bool`, `String`, `Buffer`, `()`) | `*` |
    /// | `newtype` wrapper | `*` |
    /// | `type` synonym | the target's kind |
    /// | a declared type or builtin constructor, arity `n` | `* -> … -> *` (`n` arrows) |
    /// | lowercase name (a type variable) | unknown — its binder gives it |
    ///
    /// `None` means "not a kind this table knows": a type VARIABLE (a lowercase
    /// name, whose kind its binder supplies — see the class-`arity` rule). An
    /// unknown kind is never an error: it is the caller's context that would
    /// have to judge it, and this table cannot.
    pub fn kind_of(&self, name: &str) -> Option<Kind> {
        if self.is_alias(name) {
            // A synonym's kind is its target's kind — `type IntBox = Box Int`
            // is `*`, `type BoxAlias = Box` is `* -> *`. A CYCLIC synonym has
            // no kind (and its expansion would not terminate), so the cycle
            // test runs first: the declaration check reports it, and a caller
            // that asks anyway gets `None` rather than a stack overflow.
            if self.alias_is_cyclic(name) {
                return None;
            }
            let target = self.alias_final_expr(name)?;
            return self.type_expr_kind(target, Span::new(0, 0)).ok().flatten();
        }
        // Hidden UNLIFTED type constructors (`Array#`, `MutableArray#`): their
        // result is unlifted whatever their arity. They are compiler-owned
        // (`#` cannot be written in source), so the table is one helper.
        if let Some(arity) = crate::types::compiler::is_unlifted_ctor(name) {
            return Some(Kind::of_unlifted_arity(arity));
        }
        match self.type_entry(name)? {
            // An UNBOXED type is unlifted: `Int` is `*`, `Int#` is
            // `TYPE IntRep`. ASKED OF THE TYPE, never of a stored flag — the
            // only unboxed values are `ValueTy::Prim`, so `matches!` IS the
            // levity rule and cannot disagree with itself.
            TypeEntry::Scalar(vty) if matches!(vty, ValueTy::Prim(_)) => Some(Kind::of_unlifted()),
            TypeEntry::Scalar(_) => Some(Kind::TYPE),
            TypeEntry::Newtype => Some(Kind::of_arity(
                self.newtype_info(name).map_or(0, |i| i.arity()),
            )),
            TypeEntry::Alias(target) => self.kind_of(&target),
            TypeEntry::TypeCtor { arity } => Some(Kind::of_arity(arity)),
            TypeEntry::Variable => None,
        }
    }

    /// The kind of a type EXPRESSION, or `None` when the expression involves a
    /// type variable (whose kind only its binder knows).
    ///
    /// An over-application (a constructor given more arguments than its kind
    /// accepts) is the one hard error here: `Tuple2 Int Int Int` has no kind at
    /// all. Every argument position is itself required to have kind `*`.
    fn type_expr_kind(
        &self,
        te: &crate::ast::TypeExpr,
        span: Span,
    ) -> Result<Option<Kind>, CompileError> {
        use crate::ast::TypeExpr;
        match te {
            TypeExpr::TName(n) => Ok(self.kind_of(n)),
            TypeExpr::TApp(head, args) => {
                // Each argument is checked against the kind the DECLARED
                // parameter has — not against `*` unconditionally.
                //
                // `data K m a b = K (a -> m b)` declares `m :: * -> *`, so
                // `K Maybe Double Int` must be accepted; checking the argument
                // against `*` rejected it with "expecting 1 more argument to
                // `Maybe`". A parameter used bare has arity 0, so for `Tuple2`,
                // `List` and every first-order type the rule is unchanged.
                let param_arities = self.declared_param_arity_of(&head);
                for (i, a) in args.iter().enumerate() {
                    // A type constructor's PARAMETER is a lifted slot
                    // (measured: `data D t = D t` rejects `D Int#` with
                    // "Expected a lifted type, but 'Int#' is an IntRep type"),
                    // so an unlifted argument is rejected. The arguments are
                    // checked for kind-arity FIRST so an over-applied head
                    // keeps reporting the arity error.
                    match param_arities.as_ref().and_then(|v| v.get(i)).copied() {
                        Some(want) => {
                            if let Some(got) = self.type_expr_kind(a, span)? {
                                if got.arity() != want {
                                    return Err(kind_position_error(self, a, got, span));
                                }
                            }
                            // LIFTEDNESS is a rule about TYPE slots (`*`). A
                            // parameter of arity > 0 is a CONSTRUCTOR slot
                            // (`m :: * -> *` accepts `Maybe`), and `require_lifted_type`
                            // answers "unlifted" for anything whose arity is not
                            // 0 — which rejected `K Maybe Double Int` even though
                            // the head it fills is a constructor position.
                            if want == 0 {
                                self.require_lifted_type(a, span)?;
                            }
                        }
                        None => {
                            self.check_type_kind(a, span)?;
                            self.require_lifted_type(a, span)?;
                        }
                    }
                }
                // A synonym HEAD expands to its target's head: `type L = List`
                // makes `L Int` mean `List Int`, so the kind comes from `List`.
                // A synonym's kind is its target's kind (`kind_of`), and GHC
                // accepts an unsaturated target (`type B = []`) applied later
                // (`B Int`).
                let (head, args) = self.expand_alias_head(head, args.clone());
                let Some(head_kind) = self.kind_of(&head) else {
                    // A variable head (`m b`): the binder's kind decides.
                    return Ok(None);
                };
                match head_kind.applied_to(args.len()) {
                    Some(k) => Ok(Some(k)),
                    None => Err(CompileError::Type {
                        msg: format!(
                            "too many arguments in `{}`; `{head}` has kind `{head_kind}`",
                            self.type_expr_spelling(te)
                        ),
                        span,
                    }),
                }
            }
            TypeExpr::TUnboxedTuple1(a) => {
                self.check_type_arity(a, span)?;
                Ok(Some(Kind::of_unlifted()))
            }
            TypeExpr::TUnboxedTuple2(a, b) => {
                self.check_type_arity(a, span)?;
                self.check_type_arity(b, span)?;
                Ok(Some(Kind::of_unlifted()))
            }
            TypeExpr::TUnboxedTuple3(a, b, c) => {
                self.check_type_arity(a, span)?;
                self.check_type_arity(b, span)?;
                self.check_type_arity(c, span)?;
                Ok(Some(Kind::of_unlifted()))
            }
            TypeExpr::TFunc(args, ret) => {
                // An ARROW's parts may be unlifted: measured, `(Int# -> Int#)`
                // has kind `*` and `[Int# -> Int#]` is a legal lifted list. So
                // this slot requires a TYPE (arity 0) but NOT lifted-ness —
                // that asymmetry with a constructor's parameter is the whole
                // rule, and it is why `check_type_kind` cannot be used here.
                for a in args {
                    self.check_type_arity(a, span)?;
                }
                self.check_type_arity(ret, span)?;
                Ok(Some(Kind::TYPE))
            }
            TypeExpr::TForall(_, inner) | TypeExpr::TConstrained(_, inner) => {
                self.type_expr_kind(inner, span)
            }
        }
    }

    /// Require `te` to have kind `*` — the only kind a TYPE POSITION accepts
    /// (a signature, a data field, a constructor payload, a class method's
    /// argument, an instance body's annotation).
    ///
    /// This is the single implementation of Haskell 2010 §4.1's kind rule for
    /// type positions; every enforcement point calls it, so there is exactly
    /// one wording and exactly one rule.
    pub fn check_type_kind(
        &self,
        te: &crate::ast::TypeExpr,
        span: Span,
    ) -> Result<(), CompileError> {
        match self.type_expr_kind(te, span)? {
            Some(kind) if !kind.is_type() => Err(kind_position_error(self, te, kind, span)),
            _ => Ok(()),
        }
    }

    /// The kind ARITY the declared parameters of `ctor` have, in declaration
    /// order, or `None` when `ctor` is not a declared `data` type (a builtin
    /// container, a scalar, an unknown name).
    ///
    /// Derived from the FIELDS, because a `data` declaration states its
    /// parameters' kinds only by using them: a parameter applied to `n`
    /// arguments has `n` arrows, one used bare has none. That is the same
    /// information GHC's kind inference produces, and the parser records none
    /// of it.
    ///
    /// `Some(vec![])` means "declared, takes no parameters" — a caller that
    /// needs to distinguish "no opinion" from "arity 0" can.
    fn declared_param_arity_of(&self, ctor: &str) -> Option<Vec<usize>> {
        // Only a recorded SHAPE carries field types; a builtin container has a
        // name and an arity and no fields to inspect.
        // Read the declared SHAPE through the name registry, which is where a
        // `data` declaration records its constructors and field types.
        let (data, arity) = match self.resolve_type(ctor)? {
            NameKind::Sum { data, arity } => (data.clone(), *arity),
            _ => return None,
        };
        // The field types are already converted to `ValueTy`s whose parameters
        // are the placeholders `Var(1..=arity)`, so the applied depth of a
        // parameter is readable without the source spelling.
        fn depth(v: &ValueTy, idx: u32, out: &mut usize) {
            match v {
                ValueTy::TyConApp(h, args) => {
                    if *h == idx {
                        *out = (*out).max(args.len());
                    }
                    for a in args {
                        depth(a, idx, out);
                    }
                }
                ValueTy::Con(_, _, args) => {
                    for a in args {
                        depth(a, idx, out);
                    }
                }
                ValueTy::Thunk(a, r) => {
                    depth(a, idx, out);
                    depth(r, idx, out);
                }
                _ => {}
            }
        }
        let mut arities = vec![0usize; arity];
        for c in data.constructors() {
            for f in &c.fields {
                for (k, slot) in arities.iter_mut().enumerate() {
                    depth(&f.ty, (k + 1) as u32, slot);
                }
            }
        }
        Some(arities)
    }

    /// Require `te` to denote a LIFTED type (`*` exactly) — the rule for every
    /// slot that can bind a type variable: a type constructor's argument, an
    /// `instance` head's variable, a top-level binding's type.
    ///
    /// Measured on GHC 9.10.3: `[Int#]` and `D Int#` fail with "Expected a
    /// lifted type, but 'Int#' is an IntRep type", while the SAME `Int#` is
    /// legal as a `data` field or an arrow's argument. The difference is not
    /// the type, it is whether the position UNIFIES: a field/signature states
    /// its type, a `*` slot unifies with one. So the check lives here, and the
    /// field/signature positions deliberately do not call it.
    pub fn require_lifted_type(
        &self,
        te: &crate::ast::TypeExpr,
        span: Span,
    ) -> Result<(), CompileError> {
        match self.type_expr_kind(te, span)? {
            Some(kind) if !kind.is_lifted() => Err(CompileError::Type {
                msg: format!(
                    "expecting a lifted type here, but `{}` is an unlifted type",
                    self.type_expr_spelling(te)
                ),
                span,
            }),
            _ => Ok(()),
        }
    }

    /// Require `te` to be a TYPE in the ARITY sense (`*` or an unlifted type),
    /// without constraining levity — the rule for an arrow's argument and
    /// result, which are lifted-agnostic.
    fn check_type_arity(&self, te: &crate::ast::TypeExpr, span: Span) -> Result<(), CompileError> {
        match self.type_expr_kind(te, span)? {
            Some(kind) if !kind.is_type() => Err(kind_position_error(self, te, kind, span)),
            _ => Ok(()),
        }
    }

    /// Whether a VALUE TYPE denotes an unlifted primitive. One query, so no
    /// consumer re-derives unlifted-ness from a name list.
    pub fn is_unlifted_ty(&self, v: &ValueTy) -> bool {
        match v {
            ValueTy::Prim(_) => true,
            // A `Con`/`Newtype`/`Buffer`/`Thunk`/`String`/`Int`/`Double`/
            // `Void` is a lifted data type. A dictionary is compiler evidence,
            // never a value in a `*` slot, so it is not a type at all here.
            // A polytype is a `*`-kinded type (its body is).
            ValueTy::Con(name, _, _)
                if name
                    .with_str(self, crate::types::compiler::is_unlifted_ctor)
                    .is_some() =>
            {
                true
            }
            ValueTy::UnboxedTuple1(_)
            | ValueTy::UnboxedTuple2(_, _)
            | ValueTy::UnboxedTuple3(_, _, _) => true,
            // A `Con`/`Newtype`/`Buffer`/`Thunk`/`String`/`Int`/`Double`/
            // `Void` is a lifted data type. A dictionary is compiler evidence,
            // never a value in a `*` slot, so it is not a type at all here.
            // A polytype is a `*`-kinded type (its body is).
            ValueTy::Con(..) | ValueTy::Forall(_) => false,
            _ => false,
        }
    }

    /// The type constructor a head is headed by, or `None` when the head is not
    /// a constructor application at all.
    ///
    /// Haskell 2010 §4.3.2's `T a1 … an`: the `T` is what a head MUST have, and
    /// `(a -> b)`/`(a, b)` are headed by `->`/`(,)` like any other constructor.
    fn instance_head_ctor_of(head: &crate::ast::TypeExpr) -> Option<String> {
        match head {
            crate::ast::TypeExpr::TName(n) => Some(n.clone()),
            crate::ast::TypeExpr::TApp(h, _) => Some(h.clone()),
            crate::ast::TypeExpr::TFunc(..) => Some(crate::render::render_type_key(head)),
            _ => None,
        }
    }

    /// The arguments a head applies its constructor to, as source spellings
    /// when they are bare names and as rendered keys otherwise.
    fn instance_head_args_of(head: &crate::ast::TypeExpr) -> Vec<String> {
        match head {
            crate::ast::TypeExpr::TApp(_, args) => args
                .iter()
                .map(|a| match a {
                    crate::ast::TypeExpr::TName(n) => n.clone(),
                    other => crate::render::render_type_key(other),
                })
                .collect(),
            crate::ast::TypeExpr::TFunc(args, ret) => args
                .iter()
                .chain(std::iter::once(ret.as_ref()))
                .map(|a| match a {
                    crate::ast::TypeExpr::TName(n) => n.clone(),
                    other => crate::render::render_type_key(other),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Check an `instance` HEAD against Haskell 2010 §4.3.2.
    ///
    /// The Report's rule is syntactic as much as kinded, and both halves are
    /// enforced here. A head must be
    ///
    /// ```text
    ///     (T a1 ... an)
    /// ```
    ///
    /// where `T` is a type constructor that is **not a synonym**, and
    /// `a1 ... an` are **distinct type variables**. Measured on
    /// GHC 9.10.3 with `-XHaskell2010` (the ONLY flag set):
    ///
    /// | head | Haskell 2010 |
    /// |---|---|
    /// | `M0 Int`, `M0 ()`, `M0 [a]`, `M0 (a, b)`, `M0 (Either Int)`-free | accept |
    /// | `M0 (Maybe a)`, `M0 (a -> b)`, `M0 (a, b, c)`, `M0 (Ratio a)` | accept |
    /// | `M1 Maybe`, `M1 (Either a)`, `M1 (ST s)` | accept (`* -> *` class) |
    /// | `M0 String` | **reject** — `String` is a SYNONYM (`type String = [Char]`) |
    /// | `M0 [Int]`, `M0 (Maybe Int)`, `M0 (FixedBuffer Double)`, `M0 (Tape Double)` | **reject** — a head argument must be a VARIABLE, not a type |
    /// | `M1 ((,) Int)` | **reject** — same rule (the class comment used to claim GHC accepted this; it does not) |
    /// | `M0 (a, a)`, `M0 (a -> a)`, `M0 (Int -> b)` | **reject** — the variables must be DISTINCT |
    /// | `M0 (a, b, c)` is an accept, but `M1 [a]`/`M0 []` | **reject on KIND** — `*` vs `* -> *` |
    /// | `M0 (f a)`, `M0 a` | **reject** — no head may be headed by a VARIABLE |
    ///
    /// So there are three independent judgements, applied in this order:
    /// NO SYNONYM, the syntactic `T v1 … vn` shape with distinct variables, and
    /// kind agreement between head and class variable. Accepting any of these
    /// because "it is probably what the user meant" is exactly the divergence
    /// this function must not have.
    pub fn check_instance_head(
        &self,
        class: &str,
        head: &crate::ast::TypeExpr,
        from: ModuleId,
        span: Span,
    ) -> Result<(), CompileError> {
        let Some(class_arity) = self.class_of(class, from).map(|c| c.arity) else {
            // An undeclared class is reported by class registration, not here.
            return Ok(());
        };
        let expected = Kind::of_arity(class_arity);
        let spelling = self.type_expr_spelling(head);

        // 1. THE HEAD'S OUTER CONSTRUCTOR MUST NOT BE A SYNONYM (§4.3.2: "T
        //    must not be a type synonym"). `instance M0 String` is the measured
        //    example: GHC answers `Illegal instance declaration for 'M0
        //    String' … Perhaps you intended to use TypeSynonymInstances`.
        let outer = Self::instance_head_ctor_of(head);
        if let Some(name) = &outer {
            if self.is_alias_in(name, from) {
                return Err(CompileError::Type {
                    msg: format!(
                        "illegal instance declaration for `{class} {spelling}`: `{name}` is a \
                         type synonym, and a head's type constructor may not be one (Haskell \
                         2010 §4.3.2)"
                    ),
                    span,
                });
            }
        }

        // 2. THE SYNTACTIC SHAPE: `T v1 … vn` with DISTINCT type VARIABLES.
        //    This is what rejects `M0 [Int]`, `M0 (Maybe Int)`, `M1 ((,) Int)`
        //    (a type argument, not a variable) and `M0 (a, a)` (a repeated
        //    variable), as measured above.
        //
        //    A FUNCTION head (`(a -> a)`) is `T`=`(->)` applied to every position
        //    including the result, so it takes the same rule. Its `outer` is the
        //    RENDERED spelling rather than a name, so the guard below asks the
        //    head's own SHAPE instead of testing that string as a type name.
        let is_function_head = matches!(head, crate::ast::TypeExpr::TFunc(..));
        if let Some(name) = &outer {
            if is_function_head || self.is_known_type_name(name) || self.is_type_variable(name) {
                let vars = Self::instance_head_args_of(head);
                if let Some(offender) = vars.iter().find(|v| !self.is_type_variable(v)) {
                    return Err(CompileError::Type {
                        msg: format!(
                            "illegal instance declaration for `{class} {spelling}`: `{offender}` \
                             is not a type variable, and a head must have the form \
                             `T a1 … an` with distinct variable arguments (Haskell 2010 \
                             §4.3.2)"
                        ),
                        span,
                    });
                }
                let mut seen: Vec<&String> = Vec::new();
                for v in &vars {
                    if seen.contains(&v) {
                        return Err(CompileError::Type {
                            msg: format!(
                                "illegal instance declaration for `{class} {spelling}`: the type \
                                 variable `{v}` appears more than once, but a head's variables \
                                 must be distinct (Haskell 2010 §4.3.2)"
                            ),
                            span,
                        });
                    }
                    seen.push(v);
                }
            }
        }

        // 3. A HEAD HEADED BY A VARIABLE IS ILLEGAL (`instance C a`,
        //    `instance C (f a)`). Measured: GHC answers `Illegal instance
        //    declaration for 'C (f a)': All instance types must be of the form
        //    (T a1 ... an)`.
        if matches!(outer.as_deref(), Some(n) if self.is_type_variable(n)) {
            return Err(CompileError::Type {
                msg: format!(
                    "illegal instance declaration for `{class} {spelling}`: a head's type \
                     constructor may not be a type variable (Haskell 2010 §4.3.2)"
                ),
                span,
            });
        }

        // 4. KIND AGREEMENT (§4.3.2: "The class and type must have the same
        //    kind"). `instance Monoid []` is `* -> *` against `*`; the prelude
        //    writes `Monoid [a]`. `instance Functor []` is the other direction.
        let got = self.type_expr_kind(head, span)?;
        let satisfied = match got {
            Some(k) => k == expected,
            // No kind: a nominal type whose parameters the registry does not
            // record. The syntactic rules above are all that can be applied.
            None => true,
        };
        if !satisfied {
            return Err(match got {
                Some(k) => CompileError::Type {
                    msg: format!(
                        "`{class}` expects a type constructor of kind `{expected}`, but \
                         `{spelling}` has kind `{k}`"
                    ),
                    span,
                },
                None => CompileError::Type {
                    msg: format!(
                        "`{spelling}` is not a type constructor (`{class}` expects kind \
                         `{expected}`)"
                    ),
                    span,
                },
            });
        }
        Ok(())
    }

    /// The source spelling of a type expression for diagnostics
    /// (`[Int]`, `(a, b)`, `Maybe Int`) — the form a program writes.
    ///
    /// This is NOT the instance-registry key: that one
    /// ([`crate::render::render_type_key`]) must agree byte for byte with
    /// [`value_type_key`], which keys a selector's value type by the nominal
    /// constructor names. Diagnostics quote the source form instead.
    pub fn type_expr_spelling(&self, te: &crate::ast::TypeExpr) -> String {
        crate::render::render_type_spelling(te)
    }

    /// The source spelling of a scalar value type (`Int`, `Double`, `Bool`,
    /// `String`, `Buffer`, `()`), read from the registry rather than a private
    /// table. `None` for a non-scalar value type.
    pub fn scalar_name_of(&self, v: &ValueTy) -> Option<String> {
        // `Int` and `Double` are `data` (`data Int = I# Int#`), not scalar
        // leaves, so the SCALAR table no longer holds them — but their VALUE
        // variant is still the one the compiler carries for them, and every
        // caller here wants the TYPE's name. Naming them directly keeps the
        // reverse lookup working without re-registering them as scalars, which
        // is what made `Int` ambiguous in the first place.
        match v {
            _ => {}
        }
        // The reverse lookup walks the declarations in module order, so the
        // answer is deterministic. A later registration for the same value type
        // still renames it, which is what the scalar table documented.
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            for ((n, _space), b) in &syms.declared {
                if let NameKind::Scalar { vty, .. } = &b.kind {
                    if vty == v {
                        return Some(n.clone());
                    }
                }
            }
        }
        None
    }

    /// Whether a `foreign` signature may name `name` as a SCALAR parameter.
    /// A typed registry miss (`Foo` not declared) is not a scalar either.
    /// Whether a buffer may carry the type named `name` as its SAMPLE ELEMENT
    /// (`FixedBuffer name`).
    ///
    /// Data-driven: the answer is a property of the registry entry
    /// (a `NameKind::Scalar` declaration), so supporting a second element is a
    /// one-line change at the seed, not a new list in the checker. `Double` is
    /// the only marked element today — it is the only element a program can
    /// name or observe.
    /// The element type a buffer's samples are checked against: `Double`, the
    /// lifted type a signature spells (`FixedBuffer Double`).
    ///
    /// It is built through [`ValueTy::double_ty`] — `Con("Double", [])` — and
    /// NOT as the internal `ValueTy::Double` leaf. The two are the same lifted
    /// type written differently, but only the application form unifies with a
    /// signature's `FixedBuffer Double`, and a buffer's element must be the
    /// SAME type however the buffer was spelled. Measured: a bare generator
    /// (`sine 440.0 0.5 0.0`) typed as `FixedBuffer (Con "Double")` while
    /// `… * 0.5` typed as `FixedBuffer (leaf Double)`, so the two buffers
    /// refused to unify.
    pub fn buffer_element_ty(&self) -> Option<ValueTy> {
        Some(ValueTy::double_ty(self))
    }

    /// The buffer VALUE type a bare buffer expression has
    /// (`FixedBuffer <element>`), or the element-free fallback when no scalar is
    /// marked as a buffer element (a program could not observe a buffer at all
    /// in that state).
    pub fn buffer_vty(&self) -> ValueTy {
        ValueTy::buffer_ty(
            self,
            self.buffer_element_ty()
                .unwrap_or_else(|| ValueTy::double_ty(self)),
        )
    }

    /// Build the value type a type CONSTRUCTOR application denotes.    ///
    /// This is the ONE place a `<head> <args…>` application becomes a value
    /// type, so every converter (signatures, data fields, instance heads,
    /// builtin signatures) agrees:
    ///
    /// * every application is [`ValueTy::Con`] — the ONE representation of "a
    ///   constructor applied to arguments", whether the constructor is a
    ///   declared `data` type (`IO a`, `ST s a`, a user `data Box a`), a
    ///   builtin container (`List`, `Tuple2`, `Array`) or a buffer
    ///   (`FixedBuffer elem`, `Tape elem`). Whether a name denotes an algebraic
    ///   data type is [`Self::is_declared_data`]'s question, and whether it
    ///   denotes a buffer is [`Self::is_buffer_ctor`]'s — neither is a
    ///   representation choice here.
    ///
    /// The ONE exception is a `newtype` wrapper, which is a distinct nominal
    /// type (`ValueTy::Newtype`): the unifier keeps `Newtype("Box")` apart from
    /// `Con("Box")`, so an applied wrapper must carry its arguments in the
    /// `Newtype` shape or a signature's `Box Double` would never meet the value
    /// its constructor built.
    pub fn ctor_application_in(&self, head: &str, args: Vec<ValueTy>, from: ModuleId) -> ValueTy {
        ValueTy::Con(self.intern(head), self.tycon_owner_in(head, from), args)
    }

    pub fn ctor_application(&self, head: &str, args: Vec<ValueTy>) -> ValueTy {
        ValueTy::Con(self.intern(head), self.builtin_owner(head), args)
    }

    /// Whether `name` is a DECLARED data type — a `data`/`data … = …`/abstract
    /// declaration registered in [`Self::data_types`], including the builtin
    /// shapes (`Maybe`/`Tuple2`/`Either`) and a declared opaque token (`World`).
    ///
    /// This is a QUERY about a constructor, the analogue of GHC's `isAlgType`:
    /// callers ask it to validate an instance head or to describe an FFI
    /// parameter. It never picks a type REPRESENTATION — every constructor
    /// application is the one [`ValueTy::Con`] shape.
    pub fn is_declared_data(&self, name: &str, from: ModuleId) -> bool {
        matches!(
            self.resolve(name, NameSpace::TyCon, from),
            Resolution::Declared(b)
                if matches!(
                    b.kind,
                    NameKind::Sum { .. } | NameKind::Container { .. }
                )
        )
    }

    /// Whether `name` is a buffer type CONSTRUCTOR — a name whose values carry
    /// the `Buffer`/`Num` instance tower (`FixedBuffer`, `Tape`).
    ///
    /// This is a registry question, not a spelling list: the set is seeded with
    /// [`Self::buffer_ctors`] and a new buffer type is one seed entry.
    pub fn is_buffer_ctor(&self, name: &str) -> bool {
        self.buffer_ctors.contains(name)
    }

    /// Whether a CONCRETE value type may be a buffer's sample element.
    ///
    /// The registry decides via the declared element type, so this is not a
    /// private list: `Double` is the only element today, and marking a second
    /// scalar is one edit at the seed.
    /// The registered buffer element spellings, in registration order, for a
    /// diagnostic ("the only buffer element is `Double`").
    pub fn is_buffer_element_name(&self, name: &str, from: ModuleId) -> bool {
        // BY NAME, RESOLVED IN `from`'s SCOPE. A buffer element is a property of
        // the TYPE the name denotes (`types::ffi::is_ffi_buffer_element`), and a
        // name denotes different types in different modules — a user
        // `MyDouble` is a registered scalar in ITS module and nothing anywhere
        // else. The scope is a parameter for the same reason it is on every
        // other name query.
        self.vty_of_name_in(name, from)
            .is_some_and(|t| crate::types::ffi::is_ffi_buffer_element(self, &t))
    }

    pub fn buffer_element_names(&self) -> Vec<String> {
        // The element is a TYPE (`Double`), not a scalar-table row, so the list
        // is stated here — the same reason `is_buffer_element` states it.
        vec!["Double".to_string()]
    }

    /// Whether an instance-registry KEY names a buffer type — either the bare
    /// constructor (`FixedBuffer`) or the full applied key the monomorphic
    /// prelude head registers (`FixedBuffer Double`).
    ///
    /// Data-driven off [`Self::buffer_ctors`], so the lowering kernel selector
    /// does not carry its own list of buffer spellings.
    /// Whether an instance key names the `Integer` type.
    ///
    /// `Integer` is a DECLARED sum now, so its key comes from
    /// [`value_type_key`] rather than a scalar entry; the head spelling is the
    /// same string, which is why the comparison is by NAME.
    pub fn instance_key_is_integer(&self, key: &str) -> bool {
        key == "Integer"
    }

    /// Whether an instance key names a BUFFER type (`FixedBuffer <elem>`).
    ///
    /// A buffer's instance head is the CONSTRUCTOR applied to its element, so
    /// the key is `FixedBuffer Double` and the head spelling is `FixedBuffer`.
    pub fn instance_key_is_buffer(&self, key: &str) -> bool {
        self.is_buffer_ctor(key.split(' ').next().unwrap_or(key))
    }

    /// Whether `name` is a WELL-FORMED type-level name: a registered type or a
    /// type variable (a lowercase name). `false` only for an uppercase name no
    /// declaration introduced.
    pub fn is_known_type_name(&self, name: &str) -> bool {
        self.type_entry(name).is_some()
    }

    /// Reject every type expression in `decls` that names a type the registry
    /// does not have.
    ///
    /// This is the enforcement point of Haskell 2010 §3.1: an uppercase
    /// identifier in a type position MUST name a declared type, so
    /// `f :: Word8 -> Word8` is an error rather than a function over a
    /// phantom type nothing can inhabit. A lowercase name is a type variable
    /// and always passes.
    ///
    /// Every place a program can write a type expression is walked: definition
    /// signatures (including `where`/`let` blocks), expression annotations,
    /// `data`/`newtype`/`type`/abstract declarations, constructor payloads,
    /// typeclass method and default signatures, and `instance` heads and
    /// contexts. The prelude and the builtin `foreign` catalog are not walked —
    /// they are compiler-owned and correct by construction.
    pub fn validate_type_names(&self, decls: &[Decl], from: ModuleId) -> Result<(), CompileError> {
        for decl in decls {
            self.validate_decl_type_names(decl, from)?;
        }
        Ok(())
    }

    /// [`Self::validate_type_names`] for one definition, recursing into
    /// `where` blocks and the type annotations of its body.
    fn validate_decl_type_names(&self, decl: &Decl, from: ModuleId) -> Result<(), CompileError> {
        match decl {
            // A pattern binding is rewritten by the desugarer before any
            // consumer runs; its right-hand sides hold no type to validate here.
            Decl::PatternBinding { .. } => {}
            Decl::Data {
                tyvars,
                ctors,
                span,
                ..
            } => {
                for c in ctors {
                    for (_, t, _) in &c.fields {
                        self.validate_type_expr(t, tyvars, from, *span)?;
                    }
                }
            }
            // `type A = T` / `newtype A = B`: the right-hand side must denote a
            // type, because the synonym/wrapper is resolved from it. A synonym
            // may name a synonym declared later (the env registers every alias
            // before this runs), and a chain that never reaches a type is
            // unknown.
            //
            // Haskell 2010 §4.1.2: `type` accepts ANY type on the right, so the
            // target is validated as a type EXPRESSION (`type IntBox = Box Int`
            // checks `Box`'s name and arity like any signature would). A
            // `newtype` target stays a bare name (this task does not widen it)
            // and is validated as one.
            Decl::TypeAlias {
                target, span, name, ..
            } => {
                // A synonym must name something: an expansion that meets
                // itself (`type A = B; type B = A` or `type A = Box A`)
                // denotes no type, exactly like the name-chain cycle it used
                // to be. Detected FIRST, over the DECLARATIONS, so the cycle
                // is named as such rather than surfacing as an unknown name
                // and so no later resolver walk can loop.
                if self.alias_is_cyclic(name) {
                    return Err(CompileError::Type {
                        msg: format!("cyclic type synonym `{name}`"),
                        span: *span,
                    });
                }
                // A synonym declares no type PARAMETERS (the syntax has none),
                // so a lowercase name inside its target is free and names no
                // type — `type A = a` is GHC's `Not in scope: type variable
                // 'a'`. This is the same answer the bare-name rule gave before
                // the target became an expression, so the guarantee is intact.
                // A `forall`/context binder inside the target supplies its own
                // variable, so only FREE names are checked.
                let mut unbound: Vec<String> = Vec::new();
                free_type_names(target, &mut Vec::new(), &mut unbound);
                if let Some(v) = unbound.iter().find(|n| self.is_type_variable(n)) {
                    return Err(unknown_type_error(v, *span));
                }
                self.validate_type_names_in(target, &[], from, *span)?;
                // Haskell 2010 §4.1.2 puts NO kind restriction on a `type`
                // right-hand side: GHC 9.10.3 accepts `type B = []` (`B` has
                // kind `* -> *`) and then `B Int`. What must still hold is that
                // the target HAS a kind — an over-application like
                // `type A = Maybe Int Int` has none — so the kind walk runs
                // without the `*` requirement a type POSITION imposes.
                self.type_expr_kind(target, *span)?;
            }
            Decl::Newtype {
                tyvars,
                target,
                span,
                ..
            } => {
                // The constructor's single field is validated exactly like a
                // `data` field: its own parameters are bound on the declaration
                // head (Haskell 2010 §4.2.3), and every other name must denote a
                // type of the right kind and arity.
                self.validate_type_expr(target, tyvars, from, *span)?;
            }
            Decl::Abstract { .. } => {}
            Decl::Class {
                var,
                methods,
                defaults,
                span,
                ..
            } => {
                let tyvars = vec![var.clone()];
                for (_, sig) in methods {
                    self.validate_type_expr(sig, &tyvars, from, *span)?;
                }
                for (_, body) in defaults {
                    self.validate_body_type_names(body, &tyvars, from)?;
                }
            }
            Decl::Instance {
                class,
                head,
                constraints,
                method_bodies,
                span,
                ..
            } => {
                // An instance head binds its own type variables (`Kleisli m`,
                // `Tuple2 Int Int`); a context binds its class variables.
                let mut tyvars: Vec<String> = Vec::new();
                collect_type_app_vars(head, &mut tyvars);
                tyvars.extend(constraints.iter().map(|(_, v)| v.clone()));
                // The head is kind-checked against the CLASS's expected kind,
                // not against `*`: `Functor List` binds a `* -> *` constructor,
                // `Monoid (List a)` binds a type.
                self.validate_instance_head(class, head, &tyvars, *span, from)?;
                for (_, body) in method_bodies {
                    self.validate_body_type_names(body, &tyvars, from)?;
                }
            }
            Decl::Foreign { sig, span, .. } => {
                self.validate_type_expr(sig, &[], from, *span)?;
            }
            Decl::Eval {
                sig,
                body,
                where_decls,
                span,
                ..
            } => {
                if let Some(sig) = sig {
                    self.validate_type_expr(sig, &[], from, *span)?;
                }
                for w in where_decls {
                    self.validate_decl_type_names(w, from)?;
                }
                self.validate_body_type_names(body, &[], from)?;
            }
            // The parser's equation form: the bodies live in the equations,
            // each with its own `where` block. `desugar` turns them into a
            // `Decl::Eval` before inference, so walking them here is what makes
            // an unknown type in `f 0 = …` caught either way.
            Decl::Equations {
                sig,
                equations,
                span,
                ..
            } => {
                if let Some(sig) = sig {
                    self.validate_type_expr(sig, &[], from, *span)?;
                }
                for eq in equations {
                    for w in &eq.where_decls {
                        self.validate_decl_type_names(w, from)?;
                    }
                    for (gs, b) in &eq.guards {
                        for g in gs {
                            match g {
                                crate::ast::Guard::Bool(e) => {
                                    self.validate_body_type_names(e, &[], from)?
                                }
                                crate::ast::Guard::Pat(_, e) => {
                                    self.validate_body_type_names(e, &[], from)?
                                }
                                crate::ast::Guard::Let(ds) => {
                                    for d in ds {
                                        self.validate_decl_type_names(d, from)?;
                                    }
                                }
                            }
                        }
                        self.validate_body_type_names(b, &[], from)?;
                    }
                }
            }
            Decl::Signature { sig, span, .. } => {
                self.validate_type_expr(sig, &[], from, *span)?;
            }
        }
        Ok(())
    }

    /// Reject an unknown type name anywhere in one type expression, and require
    /// the expression to have kind `*` (it is in a TYPE position).
    ///
    /// `tyvars` are the locally bound type-variable names (`data Box a` binds
    /// `a`, a typeclass binds its class variable, `forall`/`instance` bind
    /// their own); a name there is a variable whatever its case, exactly as
    /// Haskell's scoping works. With no binder in scope a LOWERCASE name is
    /// still a type variable by the lexical rule.
    ///
    /// The kind rule is [`TypeEnv::check_type_kind`] — the ONE implementation of
    /// Haskell 2010 §4.1's kind requirement for a type position, shared with the
    /// converters so no path can disagree.
    fn validate_type_expr(
        &self,
        te: &crate::ast::TypeExpr,
        tyvars: &[String],
        from: ModuleId,
        span: Span,
    ) -> Result<(), CompileError> {
        self.validate_type_names_in(te, tyvars, from, span)?;
        self.check_type_kind(te, span)?;
        // Impredicativity: a forall may not sit under a type-constructor
        // application. The root of a signature/annotation/field is legal, and
        // nested arrows inherit the root's allowance; a `TApp` argument clears
        // it.
        self.check_forall_positions(te, true, from, span)?;
        self.check_context_ambiguity(te, span)
    }

    /// Reject an AMBIGUOUS class context: a constraint whose variable does not
    /// occur in the type it constrains.
    ///
    /// Haskell 2010 §4.1.1 makes a context a condition on the type's variables,
    /// and GHC 9.10.3 enforces it as the "ambiguity check": `f :: Ix i => Int`
    /// is `Could not deduce 'Ix i0' … The type variable 'i0' is ambiguous`,
    /// because nothing in `Int` can ever choose which `i` the dictionary is for.
    /// The constraint would be silently unsatisfiable (or silently ignored),
    /// which is why the Report forbids it rather than leaving it to inference.
    ///
    /// Measured on GHC 9.10.3, and this function reproduces each answer:
    ///
    /// | signature                      | GHC    |
    /// |--------------------------------|--------|
    /// | `f :: Ix i => Int`             | reject |
    /// | `f :: forall i. Ix i => Int`   | reject |
    /// | `f :: (Ix i, Eq i) => i -> Int`| accept (mentioned) |
    /// | `f :: (Eq i, Ix j) => i -> Int`| reject (`j` absent) |
    /// | `f :: (Ix Int) => Int`         | accept (concrete, no variable) |
    /// | class method `m :: Ix i => Int`| reject |
    ///
    /// A variable bound by an INNER `forall` does not count as mentioning the
    /// outer constraint's variable: in `Ix i => (forall i. i -> i) -> Int` GHC
    /// still rejects, because the constraint's `i` and the binder's `i` are
    /// distinct variables that happen to share a name.
    fn check_context_ambiguity(
        &self,
        te: &crate::ast::TypeExpr,
        span: Span,
    ) -> Result<(), CompileError> {
        for (class, var) in context_of(te) {
            // A constraint over a DECLARED type (`Ix Int`) names no variable at
            // all, so there is nothing to be ambiguous about. It is GHC's
            // simplifiable-constraint case, not an ambiguity one.
            if !self.is_type_variable(var) {
                continue;
            }
            // The BODY of the signature, with the context's own binder removed:
            // `Ix i => i -> Int` mentions `i` in `i -> Int`, which is the
            // whole point of the rule. Shadowing inside an inner `forall` is
            // handled by `mentions_free` (it respects binders).
            let body = sig_body(te);
            if !mentions_free(body, var) {
                return Err(CompileError::Type {
                    msg: format!(
                        "ambiguous class context: `{class} {var}` does not mention `{var}` in the \
                         type it constrains, so no instance can ever be chosen for it (GHC: \
                         `The type variable '{var}0' is ambiguous`)"
                    ),
                    span,
                });
            }
        }
        Ok(())
    }

    /// Validate an `instance` HEAD: every name it mentions must exist, and the
    /// head must have the kind its class expects
    /// ([`TypeEnv::check_instance_head`]). A head is NOT a type position (it
    /// binds a constructor for a constructor class), so the kind rule here is
    /// the class's expected kind, never `*`.
    fn validate_instance_head(
        &self,
        class: &str,
        head: &crate::ast::TypeExpr,
        tyvars: &[String],
        span: Span,
        from: ModuleId,
    ) -> Result<(), CompileError> {
        self.validate_type_names_in(head, tyvars, from, span)?;
        self.check_instance_head(class, head, from, span)
    }

    /// [`Self::validate_type_expr`]'s NAME rule only: reject an unknown type
    /// name anywhere in one type expression.
    fn validate_type_names_in(
        &self,
        te: &crate::ast::TypeExpr,
        tyvars: &[String],
        from: ModuleId,
        span: Span,
    ) -> Result<(), CompileError> {
        use crate::ast::TypeExpr;
        match te {
            TypeExpr::TName(n) => {
                // A name that TWO modules declare is not "known" — GHC reports
                // `Ambiguous occurrence` at the use, which is exactly here.
                if tyvars.iter().any(|v| v == n) {
                    return Ok(());
                }
                if self.type_is_ambiguous(n) {
                    return Err(CompileError::Type {
                        msg: format!("Ambiguous occurrence `{n}`"),
                        span,
                    });
                }
                if self.is_known_type_name(n) {
                    Ok(())
                } else {
                    Err(unknown_type_error(n, span))
                }
            }
            TypeExpr::TApp(head, args) => {
                // A colliding head is ambiguous, exactly like a bare name:
                // GHC reports `Ambiguous occurrence` for `Ratio Double` too.
                if !tyvars.iter().any(|v| v == head) {
                    if self.type_is_ambiguous(head) {
                        return Err(CompileError::Type {
                            msg: format!("Ambiguous occurrence `{head}`"),
                            span,
                        });
                    }
                    if !self.is_known_type_name(head) {
                        return Err(unknown_type_error(head, span));
                    }
                }
                // A synonym HEAD names its target, so the SHAPE tests below
                // (`FixedBuffer elem`) must see the expansion: `type FB =
                // FixedBuffer` makes `FB Int` reject the same wrong element as
                // `FixedBuffer Int`.
                let (head, args) = self.expand_alias_head(head, args.clone());
                // A buffer constructor's element is CHECKED here: the one legal
                // element today is the registry's marked scalar (`Double`), so
                // `FixedBuffer Int` / `FixedBuffer Bool` name an element the
                // language does not have. The requirement is named in the error,
                // and the rule is a registry property — not a name list.
                if self.is_buffer_ctor(&head) && args.len() == 1 {
                    self.validate_buffer_element(&args[0], tyvars, from, span)?;
                }
                for a in args {
                    self.validate_type_names_in(&a, tyvars, from, span)?;
                }
                Ok(())
            }
            TypeExpr::TFunc(args, ret) => {
                for a in args {
                    self.validate_type_names_in(a, tyvars, from, span)?;
                }
                self.validate_type_names_in(ret, tyvars, from, span)
            }
            TypeExpr::TForall(bound, inner) => {
                let mut inner_vars: Vec<String> = tyvars.to_vec();
                inner_vars.extend(bound.iter().cloned());
                self.validate_type_names_in(inner, &inner_vars, from, span)
            }
            TypeExpr::TConstrained(constraints, inner) => {
                // Haskell 2010 §4.1.1: a context may constrain only TYPE
                // VARIABLES (`C a`). A concrete type (`C Int =>`) is a
                // `FlexibleContexts` extension GHC refuses under H2010.
                for (class, var) in constraints {
                    let bound = tyvars.iter().any(|v| v == var);
                    if !bound && !self.is_type_variable(var) {
                        return Err(CompileError::Type {
                            msg: format!(
                                "Non type-variable argument in the constraint: {class} {var}                                  (Haskell 2010 §4.1.1 allows only a type variable; GHC needs                                  FlexibleContexts)"
                            ),
                            span,
                        });
                    }
                }
                // A context's variables are bound by the context itself.
                let mut inner_vars: Vec<String> = tyvars.to_vec();
                inner_vars.extend(constraints.iter().map(|(_, v)| v.clone()));
                // The CLASS must be a class. Haskell 2010 §4.1.1 makes `=>` take
                // a class with a single type-variable parameter
                // (`class` → `tyvar`), so an ordinary TYPE on the left is not a
                // constraint at all. Measured on GHC 9.10.3:
                // `f :: Maybe i => i -> Int` is `Expected a constraint, but
                // 'Maybe i' is a type`, and `f :: Nope i => Int` is `Not in
                // scope: type constructor or class 'Nope'`. rill accepted the
                // first because nothing ever looked at the left-hand name.
                for (class, _) in constraints {
                    if self.type_is_ambiguous(class) {
                        return Err(CompileError::Type {
                            msg: format!("Ambiguous occurrence `{class}`"),
                            span,
                        });
                    }
                    // The class is resolved FROM THE MODULE THAT WROTE THE
                    // SIGNATURE — the same rule every other name in the same
                    // signature follows. A class the module cannot SEE is not a
                    // class here even though some other module declares one:
                    // measured on GHC 9.10.3, a module that imports `A` while
                    // hiding its class reports `Not in scope: type constructor
                    // or class 'Hidden'`. A registry-wide scan would accept it.
                    if self.class_of(class, from).is_none() {
                        return Err(CompileError::Type {
                            msg: format!(
                                "`{class}` is not a class, so `{class} …` cannot be a constraint \
                                 (GHC: `Expected a constraint, but '{class} …' is a type`)"
                            ),
                            span,
                        });
                    }
                }
                self.validate_type_names_in(inner, &inner_vars, from, span)
            }
            TypeExpr::TUnboxedTuple1(a) => self.validate_type_names_in(a, tyvars, from, span),
            TypeExpr::TUnboxedTuple2(a, b) => {
                self.validate_type_names_in(a, tyvars, from, span)?;
                self.validate_type_names_in(b, tyvars, from, span)
            }
            TypeExpr::TUnboxedTuple3(a, b, c) => {
                self.validate_type_names_in(a, tyvars, from, span)?;
                self.validate_type_names_in(b, tyvars, from, span)?;
                self.validate_type_names_in(c, tyvars, from, span)
            }
        }
    }

    /// Reject a buffer ELEMENT type the language does not have.
    ///
    /// `FixedBuffer elem` requires `elem` to be a registered buffer
    /// element ([`Self::is_buffer_element`]). A concrete wrong element
    /// (`Int`, `Bool`, `String`) is an error naming the requirement; a TYPE
    /// VARIABLE element (`FixedBuffer a` inside a polymorphic signature) is a
    /// constraint the signature makes, not a claim about a concrete element, so
    /// it passes — the call site's element is checked against the buffer's
    /// actual type when the two meet.
    fn validate_buffer_element(
        &self,
        elem: &crate::ast::TypeExpr,
        tyvars: &[String],
        from: ModuleId,
        span: Span,
    ) -> Result<(), CompileError> {
        use crate::ast::TypeExpr;
        // A synonym is TRANSPARENT: `type E = Double` makes `FixedBuffer E`
        // carry the same element as `FixedBuffer Double`.
        let expanded = self.expand_alias_expr(elem);
        let elem = &expanded;
        match elem {
            // A type variable element: a constraint on the signature, deferred
            // to the call site.
            TypeExpr::TName(n) if tyvars.iter().any(|v| v == n) || self.is_type_variable(n) => {
                Ok(())
            }
            // A concrete element is legal exactly when the FFI boundary can
            // materialise it — the ONE rule, asked of the TYPE the name denotes.
            // Keeping a registry flag for this gave the same type two answers
            // that could disagree (measured: the diagnostic named `Double` as
            // the only legal element while rejecting `Double`, because the flag
            // said the declared `data Double` was not a scalar).
            TypeExpr::TName(n) if self.is_buffer_element_name(n, from) => Ok(()),
            // An UPPERCASE name nothing declares is not an element problem: it
            // is a name that does not exist (Haskell 2010 §3.1), and the
            // diagnostic must say so rather than blame the element rule.
            TypeExpr::TName(n) if !self.is_known_type_name(n) => Err(unknown_type_error(n, span)),
            // Any other concrete element (a declared type, a newtype, a type the
            // boundary cannot materialise) is wrong.
            TypeExpr::TName(n) => Err(wrong_buffer_element_error(self, n, span)),
            // A CONCRETE element that is a type application (`String` is
            // `[Char]`, a nested buffer is `FixedBuffer Double`) must still be
            // NAMED: a diagnostic that only states the rule leaves the reader to
            // guess which element was refused.
            other => Err(CompileError::Type {
                msg: format!(
                    "wrong buffer element `{}`: a buffer's element must be a scalar type, and \
                     the only buffer element is `{}`",
                    self.type_expr_spelling(other),
                    self.buffer_element_names().join("`, `")
                ),
                span,
            }),
        }
    }

    /// [`Self::validate_type_expr`] over every type annotation inside an
    /// expression (`e :: T`, `let …`, lambdas, `case` arms).
    fn validate_body_type_names(
        &self,
        e: &Expr,
        tyvars: &[String],
        from: ModuleId,
    ) -> Result<(), CompileError> {
        match e {
            // `do` is desugared away; a stray one is validated so its
            // annotations are still checked.
            Expr::Do { stmts, result, .. } => {
                for st in stmts {
                    match st {
                        crate::ast::DoStmt::Bind(_, x) | crate::ast::DoStmt::Stmt(x) => {
                            self.validate_body_type_names(x, tyvars, from)?;
                        }
                        crate::ast::DoStmt::Let(ds) => {
                            for d in ds {
                                if !d.is_type_declaration() {
                                    self.validate_body_type_names(d.body(), tyvars, from)?;
                                }
                            }
                        }
                    }
                }
                self.validate_body_type_names(result, tyvars, from)
            }
            Expr::Annot { expr, ty, span } => {
                self.validate_type_expr(ty, tyvars, from, *span)?;
                self.validate_body_type_names(expr, tyvars, from)
            }
            Expr::Let { decls, body, .. } => {
                for d in decls {
                    self.validate_decl_type_names(d, from)?;
                }
                self.validate_body_type_names(body, tyvars, from)
            }
            Expr::Lambda { body, .. } => self.validate_body_type_names(body, tyvars, from),
            Expr::Apply { callee, arg, .. } => {
                self.validate_body_type_names(callee, tyvars, from)?;
                self.validate_body_type_names(arg, tyvars, from)
            }
            Expr::Neg(inner, _) => self.validate_body_type_names(inner, tyvars, from),
            Expr::Ctor { fields, .. } => {
                for (_, fe) in fields {
                    self.validate_body_type_names(fe, tyvars, from)?;
                }
                Ok(())
            }
            Expr::FieldProject { record, .. } => {
                self.validate_body_type_names(record, tyvars, from)
            }
            Expr::FieldUpdate { record, value, .. } => {
                self.validate_body_type_names(record, tyvars, from)?;
                self.validate_body_type_names(value, tyvars, from)
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.validate_body_type_names(scrutinee, tyvars, from)?;
                for arm in arms {
                    for (gs, b) in &arm.guards {
                        for g in gs {
                            match g {
                                crate::ast::Guard::Bool(e) => {
                                    self.validate_body_type_names(e, tyvars, from)?
                                }
                                crate::ast::Guard::Pat(_, e) => {
                                    self.validate_body_type_names(e, tyvars, from)?
                                }
                                crate::ast::Guard::Let(ds) => {
                                    for d in ds {
                                        self.validate_decl_type_names(d, from)?;
                                    }
                                }
                            }
                        }
                        self.validate_body_type_names(b, tyvars, from)?;
                    }
                }
                Ok(())
            }
            Expr::ActorParam { default, .. } => match default {
                Some(d) => self.validate_body_type_names(d, tyvars, from),
                None => Ok(()),
            },
            Expr::NumericLit(..) | Expr::Void(..) | Expr::Ch(..) | Expr::Ref(..) => Ok(()),
        }
    }

    /// Resolve a DSL type name to a value type, following type synonyms.
    ///
    /// `None` when the name denotes no type (an undeclared uppercase name) —
    /// callers report it as `unknown type name`. A lowercase name that is not a
    /// declared type is a TYPE VARIABLE and also returns `None` here: it
    /// resolves to a fresh unification variable, which is the caller's job
    /// (see [`Self::is_type_name`], the predicate that separates the two cases).
    /// [`Self::vty_of_name`], resolved in `from`'s SCOPE.
    ///
    /// The plain version asks [`Self::type_entry`], which is the name-space
    /// answer for the whole compilation rather than for one module's scope — so
    /// with two declarations of one spelling it can answer either. A type
    /// EXPRESSION belongs to the module that wrote it (Haskell 2010 §5.5.2), so
    /// a signature converted on behalf of `from` must ask there.
    ///
    /// MEASURED: `newtype IO a = IO (State# World -> Tuple2 (State# World) a)`
    /// is written in the Prelude; converting that field's `Tuple2` through the
    /// unscoped lookup answered a USER's `data Tuple2 = MyPair Double` (arity 0,
    /// so `Con(Tuple2, [])`), and the Prelude's own `(>>=)` then failed with
    /// `cannot unify Tuple2 with (State# World, a)`.
    pub fn vty_of_name_in(&self, name: &str, from: ModuleId) -> Option<ValueTy> {
        // A synonym denotes whatever its target denotes; the chain is followed
        // in ONE scope, since the alias and its target were written together.
        if let Some(target) = self.alias_target_in(name, from) {
            return self.vty_of_expr_at_in(target, 0, from);
        }
        match self.type_entry_in(name, from)? {
            TypeEntry::Scalar(vty) => Some(vty),
            TypeEntry::Alias(target) => self.vty_of_name_in(&target, from),
            TypeEntry::Newtype => {
                let args: Vec<ValueTy> = match self.type_ctor_arity_in(name, from) {
                    Some(k) if k > 0 => (0..k).map(|i| ValueTy::Var((i + 1) as u32)).collect(),
                    _ => Vec::new(),
                };
                Some(ValueTy::Con(
                    self.intern(name),
                    self.tycon_owner_in(name, from),
                    args,
                ))
            }
            // THE ARITY COMES FROM THE DECLARATION IN `from`'s SCOPE.
            //
            // This is the measured defect: a bare type name answered
            // `Con(name, [])` regardless of the type's arity, so the Prelude's
            // `Tuple2 (State# World) a` collapsed to `Con(Tuple2, [])` and the
            // right-hand side of the same unification was the real pair.
            TypeEntry::TypeCtor { .. } => {
                let arity = self.type_ctor_arity_in(name, from);
                let args: Vec<ValueTy> = match arity {
                    Some(k) if k > 0 => (0..k).map(|i| ValueTy::Var((i + 1) as u32)).collect(),
                    _ => Vec::new(),
                };
                Some(ValueTy::Con(
                    self.intern(name),
                    self.tycon_owner_in(name, from),
                    args,
                ))
            }
            TypeEntry::Variable => None,
        }
    }

    /// [`Self::vty_of_expr_at`] in `from`'s scope.
    fn vty_of_expr_at_in(&self, te: &TypeExpr, depth: usize, from: ModuleId) -> Option<ValueTy> {
        self.vty_of_expr_binders(te, depth, from, &HashMap::new())
    }

    /// [`Self::vty_of_expr_at_in`] with a lexical overlay of forall-bound names.
    ///
    /// A name bound by an enclosing `forall` resolves to its binder id rather
    /// than through the registry (`vty_of_name_in` answers `None` for a free
    /// lowercase name, so without this overlay a bound `a` inside a nested
    /// forall would vanish). The overlay shadows any outer declaration.
    fn vty_of_expr_binders(
        &self,
        te: &TypeExpr,
        depth: usize,
        from: ModuleId,
        binders: &HashMap<String, TypeVarId>,
    ) -> Option<ValueTy> {
        if depth > MAX_VALUE_RESOLVE_DEPTH {
            return None;
        }
        match te {
            TypeExpr::TName(n) => {
                if let Some(id) = binders.get(n) {
                    return Some(ValueTy::Var(*id));
                }
                if let Some(target) = self.alias_target_in(n, from) {
                    // A synonym that expands to a forall in a type position is
                    // a polytype at that position (root-synonym signature
                    // handling is done before this converter sees the outer
                    // prefix).
                    let target = target.clone();
                    return self.vty_of_expr_binders(&target, depth + 1, from, binders);
                }
                self.vty_of_name_in(n, from)
            }
            TypeExpr::TApp(head, args) => {
                let arg_tys: Vec<ValueTy> = args
                    .iter()
                    .map(|a| self.vty_of_expr_binders(a, depth + 1, from, binders))
                    .collect::<Option<Vec<_>>>()?;
                if let Some(id) = binders.get(head) {
                    return Some(ValueTy::TyConApp(*id, arg_tys));
                }
                // THE HEAD ALREADY CARRIES ITS OWN APPLICATION.
                //
                // `vty_of_name_in` resolves through the synonym chain, so an
                // alias head (`type F = Tuple2 Int`) answers `Tuple2` with the
                // target's spine, and a bare type name answers with the
                // declaration's parameter slots. The syntactic arguments FILL
                // those slots in order; any surplus is appended (an alias of a
                // partially applied target, whose spine is longer).
                let head_ty = self.vty_of_name_in(head, from)?;
                Some(match head_ty {
                    ValueTy::Con(sym, sym_owner, declared) if self.is_alias(head) => {
                        // A SYNONYM TAKES WHATEVER ITS TARGET STILL WANTS.
                        //
                        // `type L = []` denotes `List a` — the target is
                        // PARAMETERISED, so `L Int` FILLS its open slot.
                        // `type F = Tuple2 Int` denotes a partially applied
                        // target with a CONCRETE argument in place, so `F Bool`
                        // APPENDS. The TARGET's arity decides: as many of the
                        // syntactic arguments as it still wants go into the
                        // spine, and any surplus is appended.
                        let target = self.alias_final_expr(head);
                        let head_name: String = match &target {
                            Some(TypeExpr::TApp(t, _)) | Some(TypeExpr::TName(t)) => t.clone(),
                            _ => sym.as_str(self),
                        };
                        // PLACEHOLDER SLOTS ARE OPEN; CONCRETE ONES ARE TAKEN.
                        //
                        // A synonym's spine carries the target's OWN parameter
                        // slots as placeholders (`type L = []` → `List Var(1)`),
                        // so those are what the syntactic arguments fill. A
                        // target that already names a concrete argument (`type
                        // F = Tuple2 Int`) has none open, so `F Bool` APPENDS.
                        let mut full = declared;
                        let mut given = arg_tys.iter();
                        for slot in full.iter_mut() {
                            let placeholder = matches!(slot, ValueTy::Var(k) if *k <= 16);
                            if placeholder {
                                if let Some(actual) = given.next() {
                                    *slot = actual.clone();
                                }
                            }
                        }
                        full.extend(given.cloned());
                        let _ = &head_name;
                        ValueTy::Con(sym, sym_owner, full)
                    }
                    ValueTy::Con(sym, sym_owner, _) => ValueTy::Con(sym, sym_owner, arg_tys),
                    other => other,
                })
            }
            TypeExpr::TFunc(args, ret) => {
                let mut cur = self.vty_of_expr_binders(ret, depth + 1, from, binders)?;
                for a in args.iter().rev() {
                    let at = self.vty_of_expr_binders(a, depth + 1, from, binders)?;
                    cur = ValueTy::thunk(at, cur);
                }
                Some(cur)
            }
            TypeExpr::TForall(bound, inner) => {
                // A nested forall becomes a polytype. Bound ids start above the
                // declaration shape placeholders (`Var(1..)` ≤ 16) and grow
                // with the nesting depth; each `Forall` node owns its own scope,
                // so sibling foralls never share a binder semantically.
                let base = 1024 + (depth as u32) * 64;
                let mut vars = Vec::with_capacity(bound.len());
                let mut inner_binders = binders.clone();
                for (i, name) in bound.iter().enumerate() {
                    let id = base + i as u32;
                    vars.push((id, name.clone()));
                    inner_binders.insert(name.clone(), id);
                }
                // A directly-following class context belongs to this forall;
                // constraints over this forall's own binders are recorded here.
                let (constraints, body_te) = match inner.as_ref() {
                    TypeExpr::TConstrained(cs, body) => {
                        let cons = cs
                            .iter()
                            .filter_map(|(class, v)| {
                                inner_binders
                                    .get(v)
                                    .filter(|id| **id >= base && **id < base + bound.len() as u32)
                                    .map(|id| (class.clone(), *id))
                            })
                            .collect();
                        (cons, body.as_ref())
                    }
                    other => (Vec::new(), other),
                };
                let body = self.vty_of_expr_binders(body_te, depth + 1, from, &inner_binders)?;
                Some(ValueTy::Forall(Box::new(PolyTy {
                    vars,
                    constraints,
                    body,
                })))
            }
            TypeExpr::TConstrained(_, inner) => {
                // A context with no enclosing forall is transparent at the
                // value-type level, matching the old converter.
                self.vty_of_expr_binders(inner, depth + 1, from, binders)
            }
            TypeExpr::TUnboxedTuple1(a) => Some(ValueTy::UnboxedTuple1(Box::new(
                self.vty_of_expr_binders(a, depth + 1, from, binders)?,
            ))),
            TypeExpr::TUnboxedTuple2(a, b) => Some(ValueTy::UnboxedTuple2(
                Box::new(self.vty_of_expr_binders(a, depth + 1, from, binders)?),
                Box::new(self.vty_of_expr_binders(b, depth + 1, from, binders)?),
            )),
            TypeExpr::TUnboxedTuple3(a, b, c) => Some(ValueTy::UnboxedTuple3(
                Box::new(self.vty_of_expr_binders(a, depth + 1, from, binders)?),
                Box::new(self.vty_of_expr_binders(b, depth + 1, from, binders)?),
                Box::new(self.vty_of_expr_binders(c, depth + 1, from, binders)?),
            )),
        }
    }

    /// Whether `class` has a registered instance at the concrete TYPE `ty`.
    ///
    /// One query, used by both separated inference stages: stage 2 asks it of a
    /// variable unification made concrete (a `false` there is the
    /// `no instance of …` error), and stage 3 asks it of each default candidate
    /// (`false` disqualifies the candidate). Answering it in one place is what
    /// keeps "has an instance" a single judgement rather than a `matches!` list
    /// of type names.
    ///
    /// The registry is keyed by the value-type KEY, falling back to the HEAD
    /// constructor name for a structurally derived instance (`derive_eq_ord`
    /// keys `Eq Array`, which answers every `Array i e`). The fallback is the
    /// same one [`crate::types::infer::method_dispatch_key`] applies, so an
    /// instance this says exists is one dispatch can actually select.
    pub(crate) fn instance_exists(&self, class: &str, ty: &ValueTy, from: ModuleId) -> bool {
        if let Some(key) = value_type_key(self, ty) {
            if self.instance_of(class, key.as_str(), from).is_some() {
                return true;
            }
        }
        match self.type_name_of_vty(ty) {
            Some(head) => self.instance_of(class, head.as_str(), from).is_some(),
            None => false,
        }
    }

    /// The value type a type EXPRESSION denotes, expanding type synonyms.
    ///
    /// This is the expression form of [`Self::vty_of_name`]: names resolve
    /// through the registry, an application is the one [`ValueTy::Con`] shape
    /// built by [`Self::ctor_application`], and a function type is
    /// [`ValueTy::Thunk`]. `None` when a name denotes no type (an unknown
    /// uppercase name, or a type variable — which is the caller's binder to
    /// supply).
    ///
    /// Expansion is DEPTH-LIMITED ([`MAX_VALUE_RESOLVE_DEPTH`]) so a synonym
    /// that expands into itself (`type A = Box A`) cannot recurse forever; such
    /// a cycle is already rejected by the declaration check
    /// ([`Self::validate_type_names`]).
    pub fn vty_of_expr(&self, te: &TypeExpr, from: ModuleId) -> Option<ValueTy> {
        self.vty_of_expr_at_in(te, 0, from)
    }

    /// A user-facing spelling of a value type for diagnostics: nominals by
    /// name, SCALARS by their registry spelling, and type variables by letter
    /// (`a`, `b`, …) so a partially-resolved function type still reads like a
    /// type.
    ///
    /// A type that a SYNONYM in scope denotes is spelled with BOTH names —
    /// ``[Char] (String)`` — because the two are the same type: Haskell 2010
    /// §6.1.2 declares `type String = [Char]`, so a user who wrote `String`
    /// must recognise their own spelling in the diagnostic it produced. GHC
    /// 9.10.3 does exactly that (`Couldn't match type ‘[Char]’ with ‘Double’`
    /// plus `Actual: String`); printing only the expansion tells the reader the
    /// error is about a type they never wrote.
    ///
    /// The scalar spellings come from [`Self::scalars`], so a name added to the
    /// registry renders under that name with no separate table to update.
    pub fn type_spelling(&self, t: &ValueTy) -> String {
        let mut names: HashMap<TypeVarId, String> = HashMap::new();
        let base = self.type_spelling_named(t, &mut names);
        match self.synonym_for(t) {
            Some(alias) if alias != base => format!("{base} ({alias})"),
            _ => base,
        }
    }

    /// A synonym IN SCOPE whose target is exactly `t`, spelled the way a user
    /// writes it.
    ///
    /// Derived from the alias bindings themselves, so no second table can drift
    /// from them, and ordered by module id so the answer never depends on hash
    /// order. `None` for a type no synonym denotes — the common case, which
    /// keeps an ordinary diagnostic free of decoration.
    fn synonym_for(&self, t: &ValueTy) -> Option<String> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            // `continue`, not `?`: one module the table does not hold is not a
            // reason to abandon the search for a synonym.
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            let mut spelled: Vec<&String> = syms
                .declared
                .iter()
                .filter(|(_, b)| matches!(b.kind, NameKind::Alias(_)))
                .map(|(k, _)| &k.0)
                .collect();
            spelled.sort();
            for name in spelled {
                if let Some(NameKind::Alias(target)) = syms
                    .declared
                    .get(&(name.to_string(), NameSpace::TyCon))
                    .map(|b| &b.kind)
                {
                    // The TARGET is a `TypeExpr`, and `vty_of_expr_at` is the one
                    // reader that turns one into a value type (a parameterized
                    // target resolves as an application), so the comparison is
                    // against the same fact the type checker used.
                    if let Some(denoted) = self.vty_of_expr_at_in(target, 0, id) {
                        if &denoted == t {
                            return Some(name.clone());
                        }
                    }
                }
            }
        }
        None
    }

    /// [`Self::type_spelling`] with a shared variable-naming map, so the same
    /// variable keeps its letter throughout one rendered type.
    /// [`Self::type_spelling_named`] for a caller that wants to SEED the naming
    /// (`{"i"}` for the variable a diagnostic is about), so the printed shape
    /// shows which position that variable occupies.
    pub(crate) fn type_spelling_named_public(
        &self,
        t: &ValueTy,
        names: &mut HashMap<TypeVarId, String>,
    ) -> String {
        self.type_spelling_named(t, names)
    }

    fn type_spelling_named(&self, t: &ValueTy, names: &mut HashMap<TypeVarId, String>) -> String {
        let var_name = |id: TypeVarId, names: &mut HashMap<TypeVarId, String>| {
            let next = names.len();
            names
                .entry(id)
                .or_insert_with(|| {
                    let letter = (b'a' + (next % 26) as u8) as char;
                    letter.to_string()
                })
                .clone()
        };
        match t {
            // A buffer is spelled by its CONSTRUCTOR and its element:
            // `FixedBuffer Double`. The bare registry name `Buffer` is an
            // alias-level spelling for a buffer value, never a diagnostic that
            // hides which element was expected.
            // An unboxed primitive is spelled by the name it is registered
            // under (`Int#`), never `Prim("Int#")`.
            ValueTy::Prim(n) => self.name_of(*n),
            // A never-returning expression may stand at ANY type, so the only
            // honest spelling is the polymorphic one GHC prints.
            ValueTy::Bottom => "forall a. a".to_string(),
            // A dictionary is not a data type, so it has no nominal name — spell
            // it as the class witness it is.
            ValueTy::Dict(class) => format!("Dict {}", self.name_of(*class)),
            ValueTy::Forall(p) => {
                // `forall a b. C a => body`, binding this forall's own names
                // over any outer naming so an inner binder that shadows an
                // outer letter is spelled distinctly enough (`a`, `b`, …).
                let mut names = names.clone();
                for (id, _) in &p.vars {
                    let next = names.len();
                    let letter = (b'a' + (next % 26) as u8) as char;
                    names.insert(*id, letter.to_string());
                }
                let vars: Vec<String> = p
                    .vars
                    .iter()
                    .map(|(id, _)| names.get(id).cloned().unwrap_or_else(|| "a".into()))
                    .collect();
                let ctx = if p.constraints.is_empty() {
                    String::new()
                } else {
                    let cs: Vec<String> = p
                        .constraints
                        .iter()
                        .map(|(class, id)| {
                            format!(
                                "{class} {}",
                                names.get(id).cloned().unwrap_or_else(|| "a".into())
                            )
                        })
                        .collect();
                    if cs.len() == 1 {
                        format!("{} => ", cs[0])
                    } else {
                        format!("({}) => ", cs.join(", "))
                    }
                };
                let body = self.type_spelling_named(&p.body, &mut names);
                format!("forall {}. {ctx}{body}", vars.join(" "))
            }
            ValueTy::UnboxedTuple1(a) => {
                format!("(# {} #)", self.type_spelling_named(a, names))
            }
            ValueTy::UnboxedTuple2(a, b) => format!(
                "(# {}, {} #)",
                self.type_spelling_named(a, names),
                self.type_spelling_named(b, names)
            ),
            ValueTy::UnboxedTuple3(a, b, c) => format!(
                "(# {}, {}, {} #)",
                self.type_spelling_named(a, names),
                self.type_spelling_named(b, names),
                self.type_spelling_named(c, names)
            ),
            ValueTy::Con(n, _, args) => {
                // A built-in FORM is spelled with the syntax the user wrote
                // (`[Int]`, `(a, b)`, `()`), not with the internal constructor
                // name — a diagnostic must quote the form the signature is
                // written in. For `Unit` that syntax is the empty tuple: GHC
                // 9.10.3's `:info ()` prints `data Unit = ()`, and `data Unit2
                // = ()` is rejected with `Illegal binding of an existing name`,
                // so `()` is the form a user writes. (GHC also keeps the name
                // `Unit` OUT of user scope; rill registers it in `Compiler`
                // beside `Int`/`Double`/`Maybe`, whose names ARE in scope, so
                // rill accepts both spellings and PRINTS the source one.)
                if let Some(spelling) = self.source_spelling_named(&self.name_of(*n), args, names) {
                    spelling
                } else if args.is_empty() {
                    self.name_of(*n)
                } else {
                    let rendered: Vec<String> = args
                        .iter()
                        .map(|a| self.type_spelling_named(a, names))
                        .collect();
                    format!("{} {}", self.name_of(*n), rendered.join(" "))
                }
            }
            ValueTy::Thunk(..) => {
                // A function type spells as `A -> B -> R`: the NEST is the
                // arity, so walking it IS the flattening.
                let (args, ret) = flatten_thunk(t);
                let mut parts: Vec<String> = args
                    .iter()
                    .map(|a| {
                        let s = self.type_spelling_named(a, names);
                        if s.contains(' ') && !s.starts_with('(') {
                            format!("({s})")
                        } else {
                            s
                        }
                    })
                    .collect();
                parts.push(self.type_spelling_named(ret, names));
                parts.join(" -> ")
            }
            ValueTy::Var(v) | ValueTy::TyConVar(v) => var_name(*v, names),
            ValueTy::TyConApp(f, args) => {
                let head = var_name(*f, names);
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.type_spelling_named(a, names))
                    .collect();
                format!("{head} {}", rendered.join(" "))
            }
        }
    }

    /// The SOURCE spelling of a built-in list or tuple CONSTRUCTOR application —
    /// `[Int]` for `List Int`, `(a, b)` for `Tuple2 a b` — or `None` when the head
    /// is not one of those or is not fully applied.
    ///
    /// Haskell 2010 §3.7 spells these two constructors with bracket/comma
    /// syntax, and the parser desugars that syntax to the nominal application
    /// (see [`crate::parser`]), so a diagnostic that printed the nominal form
    /// would quote a spelling no program contains. A partially applied head
    /// (`List`, `Tuple2 a`) has no source spelling: the nominal form is the only
    /// thing that can name it.
    fn source_spelling_named(
        &self,
        head: &str,
        args: &[ValueTy],
        names: &mut HashMap<TypeVarId, String>,
    ) -> Option<String> {
        match (head, args) {
            (crate::types::ty::LIST_TY, [elem]) => {
                Some(format!("[{}]", self.type_spelling_named(elem, names)))
            }
            ("Tuple2", [first, second]) => Some(format!(
                "({}, {})",
                self.type_spelling_named(first, names),
                self.type_spelling_named(second, names)
            )),
            _ => None,
        }
    }

    /// Every declared class `(name, info)` in the whole registry, in module
    /// order.
    ///
    /// The REGISTRY-WIDE scan, for questions about the vocabulary itself (which
    /// class declares this method name, superclass validation over every
    /// module). A query on behalf of a MODULE takes
    /// [`Self::class_entries_from`].
    pub fn all_class_entries(&self) -> Vec<(String, ClassInfo)> {
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        let mut out = Vec::new();
        for id in ids {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            let mut names: Vec<&(String, NameSpace)> = syms.declared.keys().collect();
            names.sort();
            for key in names {
                let n = &key.0;
                if let NameKind::Class(c) = &syms.declared[key].kind {
                    out.push((n.clone(), c.clone()));
                }
            }
        }
        out
    }

    /// Whether `method` is declared with zero arguments (e.g. `mempty: m`).
    pub(crate) fn is_nullary_method(&self, class: &str, method: &str, from: ModuleId) -> bool {
        self.class_of(class, from)
            .and_then(|c| c.methods.iter().find(|(m, _)| m == method))
            .map(|(_, s)| s.arg_count() == 0)
            .unwrap_or(false)
    }

    /// Find the class whose method dictionary declares `method`. Returns
    /// `None` when no class declares it (the name may be a definition or
    /// builtin) and when several classes declare the same method name
    /// (ambiguous — the caller reports it as unresolvable).
    /// The SCHEME a class method declares (§4.1.2 + §4.3.1).
    ///
    /// A method's type is its signature (`mappend :: m -> m -> m`) with the
    /// CLASS's variable quantified and the class as its constraint, so the
    /// scheme is `Monoid m => m -> m -> m`. Building it here means the binding
    /// table holds the same kind of record for a method as for a definition,
    /// which is what lets a consumer resolve the dictionary from the TYPE
    /// instead of asking whether a name happens to be a method.
    ///
    /// `class_var_var` is the id the class variable has in `ty`; `constraints`
    /// names that SAME id, so the context and the type always speak about one
    /// variable — the invariant `Scheme::constraints` documents.
    fn method_scheme(
        &self,
        from: ModuleId,
        class_var: &str,
        class_name: &str,
        sig: &crate::ast::TypeExpr,
    ) -> std::sync::Arc<Scheme> {
        let class_var_var: TypeVarId = 1;
        // ONE ID PER DISTINCT VARIABLE IN THE SIGNATURE.
        //
        // `class_var_pattern_vty` allocates an id for every free lowercase name
        // it meets, and the scheme QUANTIFIES them (`vars`), so the ids only have
        // to be DISTINCT WITHIN THIS SCHEME — uniqueness across the program is
        // not needed for a quantified scheme. A single fixed id served every name
        // and collapsed them: MEASURED, `foldl`'s `(a -> b -> a) -> a -> t a -> a`
        // came out `(a -> a -> a) -> a -> (b a) -> a`, where three variables had
        // become one.
        let mut next: TypeVarId = class_var_var + 1;
        let vty = crate::types::infer::class_var_pattern_vty(
            self,
            from,
            class_var,
            class_var_var,
            sig,
            || {
                let v = next;
                next += 1;
                ValueTy::Var(v)
            },
        );
        // The quantified set is whatever the signature actually mentions — the
        // class variable plus every other free name — so the scheme's `vars` and
        // its type speak about the same ids (the invariant `Scheme::constraints`
        // documents).
        let mut vars: Vec<TypeVarId> = vec![class_var_var];
        if next > class_var_var + 1 {
            vars.extend((class_var_var + 1)..next);
        }
        std::sync::Arc::new(Scheme {
            lam_count: sig.arg_count(),
            wrote_params: true,
            vars,
            constraints: vec![(class_name.to_string(), class_var_var)],
            ty: ArrowTy { vty },
            // A method's body is the INSTANCE's (or the class default's), never
            // this declaration's: the class states the signature, so there is no
            // body to follow here.
            body: None,
        })
    }

    pub fn class_of_method(&self, method: &str, from: ModuleId) -> Option<String> {
        // A method is a DECLARED name, so the question is a resolution, not a
        // scan: the module that declares the class declares its methods, and
        // `resolve` already applies §5.5.2 (one entity through several routes is
        // one answer; two distinct entities are `Ambiguous`).
        //
        // An AMBIGUOUS method still answers with its class, because every
        // candidate declares the same method and the caller needs the class to
        // type the call. The collision itself is reported from
        // [`Self::method_is_ambiguous`] — GHC's `Ambiguous occurrence` belongs to
        // the USE, while "which class does this method belong to" has an answer
        // for every candidate here.
        match self.resolve(method, NameSpace::Var, from) {
            Resolution::Declared(b) => match &b.kind {
                NameKind::Method { class, .. } => Some(class.clone()),
                _ => None,
            },
            Resolution::Ambiguous(routes) => routes.iter().find_map(|b| match &b.kind {
                NameKind::Method { class, .. } => Some(class.clone()),
                _ => None,
            }),
            _ => None,
        }
    }

    /// Whether `method` is declared by MORE THAN ONE module, as seen from
    /// `from`.
    ///
    /// GHC reports the collision at the use (`Ambiguous occurrence`), never at
    /// the declaration, so a caller that finds no single owner asks this to tell
    /// "ambiguous" from "absent".
    pub fn method_is_ambiguous(&self, method: &str, from: ModuleId) -> bool {
        matches!(
            self.resolve(method, NameSpace::Var, from),
            Resolution::Ambiguous(_)
        )
    }

    /// The DSL type name of a concrete value type, used to look up instances
    /// (`Double`, `Int`, a data type name, a newtype name, a builtin ctor
    /// application's head like `List`/`Map`). `None` for unresolved type
    /// variables and function types — a method call or Ord-constrained key
    /// over such an argument cannot select an instance at compile time.
    ///
    /// A scalar's spelling comes from [`Self::scalars`] (the one registry).
    /// `FixedBuffer` instead of the registered `Buffer` is deliberate: a buffer
    /// value's instance head is the constructor that provides its `Num`
    /// dictionary.
    pub fn type_name_of_vty(&self, v: &ValueTy) -> Option<String> {
        match v {
            // A buffer value's nominal type is `FixedBuffer`: that is the
            // instance head that provides its `Num` dictionary. The element is
            // checked, but instance lookup is keyed by the CONSTRUCTOR (the
            // prelude declares `instance Num (FixedBuffer Double)`, a
            // monomorphic head whose key is the full applied type — see
            // [`value_type_key`]).
            ValueTy::Con(n, _, _) => Some(n.as_str(self)),
            // A dictionary is not a nominal data type. Its payload is the
            // CLASS name, which names a class — never a type an instance can be
            // registered for, so it must not select an instance.
            ValueTy::Dict(_) => None,
            _ => None,
        }
    }

    /// Match a class-var signature pattern against a concrete value type.
    /// `f a` (pattern head is the class var) matches `Con(crate::types::ty::LIST_TY, [Int])`
    /// by binding the class var to the constructor and unifying the remaining
    /// pattern args with the concrete's args positionally. Open collections
    /// carry no capacity slot. Returns the bound constructor name on success.
    pub fn match_ctor_pattern(
        &self,
        class_var: &str,
        pat: &ValueTy,
        concrete: &ValueTy,
        subst: &mut Subst,
    ) -> Option<String> {
        if let ValueTy::Con(f, _, p_args) = pat {
            if f.is(self, class_var) {
                // The concrete side is a constructor application: a builtin
                // (`List`, `Maybe`), a declared data type (`Box`), or a
                // NEWTYPE (`IO`, `ST s`, `STM` — GHC declares all three as
                // newtypes). A newtype head must match here too, or
                // `(>>=)`/`pure`/`fmap` at `IO`/`ST`/`STM` find no instance.
                //
                // Both sides are NORMALIZED first: the class-var pattern is
                // built as `Con("m", …)` while the container may be a
                // `Newtype`, and the unifier compares variants strictly.
                let (c, c_args) = match normalize_ctor_app(concrete) {
                    ValueTy::Con(c, _, a) => (c, a),
                    _ => return None,
                };
                // Match the pattern args positionally against the concrete's.
                if p_args.len() != c_args.len() {
                    return None;
                }
                for (pa, ca) in p_args.iter().zip(c_args.iter()) {
                    if unify_value(self, pa, ca, subst, Span::new(0, 0)).is_err() {
                        return None;
                    }
                }
                return Some(c.as_str(self));
            }
        }
        None
    }

    /// Reject a recursive data type or newtype, in STRICT mode only.
    ///
    /// A recursive `data` declaration is LEGAL Haskell 2010 (`data Chain = Cons
    /// Double Chain | End Double`, and `data [] a = [] | a : [a]` is the
    /// Report's own list); GHC 9.10.3 accepts it with no extension. rill's
    /// restriction is therefore a limitation of ONE evaluation strategy, not a
    /// rule of the language: Strict mode represents a value eagerly, so a
    /// self-referential type would materialise an unbounded arena subtree and
    /// defeat the capacity bound (`subtree_size`) and RC soundness (spec §9.1).
    /// Complete mode represents it lazily — the tail of a `Cons` is a THUNK
    /// that is deliberately not forced — which is exactly how
    /// `[1..]` is representable at all.
    ///
    /// Callers must therefore invoke this in Strict mode only; Complete mode
    /// skips the check because there is nothing to reject.
    pub fn check_acyclic(&self) -> Result<(), CompileError> {
        // A REGISTRY-WIDE integrity check: every declaration in every module,
        // not the ones one reader can see. `data_types` used to be that list; it
        // is now walked off the owner tables, module by module, in id order so
        // the first cycle reported does not depend on hash order.
        let mut ids: Vec<ModuleId> = self.symbols.keys().copied().collect();
        ids.sort_unstable();
        let mut visiting = HashSet::new();
        for id in ids {
            let Some(syms) = self.symbols.get(&id) else {
                continue;
            };
            let mut names: Vec<&(String, NameSpace)> = syms.declared.keys().collect();
            names.sort();
            for key in names {
                let name = &key.0;
                if matches!(syms.declared[key].kind, NameKind::Sum { .. }) {
                    self.check_acyclic_name(id, name, &mut visiting)?;
                }
            }
        }
        visiting.clear();
        for (name, _) in self.newtype_entries() {
            self.check_acyclic_newtype(&name, &mut visiting)?;
        }
        Ok(())
    }

    fn check_acyclic_name(
        &self,
        module: ModuleId,
        name: &str,
        visiting: &mut HashSet<String>,
    ) -> Result<(), CompileError> {
        // `List` is DELIBERATELY self-referential (`data List a = [] | a : [a]`)
        // and is the one type exempt from the acyclic contract. The contract
        // exists because "a self-referential declaration would materialise an
        // unbounded subtree and exhaust the arena" — that reasoning does not
        // apply here: the spine lives in its own arena variant
        // (`Value::Cons(head, tail)`), the tail is a THUNK or another `Cons`
        // that is deliberately NOT forced, and every consumer walks it one cell
        // at a time. This is what makes `[1..]`-style infinite lists
        // representable at all, and GHC 9.10.3 declares the same type in
        // `ghc-prim`: `data List a = [] | a : [a]`.
        if name == crate::types::ty::LIST_TY {
            return Ok(());
        }
        if !visiting.insert(name.to_string()) {
            return Err(CompileError::Type {
                msg: format!(
                    "recursive data type `{name}` is not supported in v1 (acyclicity is required)"
                ),
                span: Span::new(0, 0),
            });
        }
        if let Some(info) = self.data_of_owned(name, module) {
            for field in info.constructors().iter().flat_map(|c| c.fields.iter()) {
                if let ValueTy::Con(inner, inner_owner, _) = &field.ty {
                    // A field names a type, which may live in ANY module; the
                    // owner carried on the type is the module that declares it.
                    let inner = inner.as_str(self);
                    match self.symbols.get(inner_owner).and_then(|s| {
                        s.declared
                            .get(&(inner.clone(), NameSpace::TyCon))
                            .map(|b| (*inner_owner, b))
                    }) {
                        Some((owner, b)) if matches!(b.kind, NameKind::Sum { .. }) => {
                            self.check_acyclic_name(owner, &inner, visiting)?
                        }
                        _ => self.check_acyclic_newtype(&inner, visiting)?,
                    }
                }
            }
        }
        visiting.remove(name);
        Ok(())
    }

    fn check_acyclic_newtype(
        &self,
        name: &str,
        visiting: &mut HashSet<String>,
    ) -> Result<(), CompileError> {
        if !visiting.insert(name.to_string()) {
            return Err(CompileError::Type {
                msg: format!(
                    "recursive newtype `{name}` is not supported in v1 (acyclicity is required)"
                ),
                span: Span::new(0, 0),
            });
        }
        let res = match self.newtype_field_vty(name, &[]) {
            Some(inner) => match inner {
                ValueTy::Con(data_name, data_owner, _) => {
                    // The inner type may live in another module; the owner
                    // carried on the type names the module that declares it.
                    let inner = data_name.as_str(self);
                    match self.symbols.get(&data_owner).and_then(|s| {
                        s.declared
                            .get(&(inner.clone(), NameSpace::TyCon))
                            .map(|b| (data_owner, b))
                    }) {
                        Some((owner, b)) if matches!(b.kind, NameKind::Sum { .. }) => {
                            self.check_acyclic_name(owner, &inner, visiting)
                        }
                        _ => self.check_acyclic_newtype(&inner, visiting),
                    }
                }
                ValueTy::Con(nw_name, nw_owner, _) => {
                    let _ = nw_owner;
                    self.check_acyclic_newtype(&nw_name.as_str(self), visiting)
                }
                _ => Ok(()),
            },
            None => Ok(()),
        };
        visiting.remove(name);
        res
    }

    /// Resolve a typeclass method call: the class declaring `method`, the
    /// concrete type name `ty_name`, and the matching instance's method body
    /// `(parameter bindings, body)`. Returns `None` when no class declares
    /// `method` or no instance binds `ty_name`.
    pub fn resolve_method(
        &self,
        method: &str,
        ty_name: &str,
        from: ModuleId,
    ) -> Option<(String, Vec<String>, Expr)> {
        self.resolve_method_owned(method, ty_name, from)
            .map(|(c, p, b, _)| (c, p, b))
    }

    /// [`Self::resolve_method`] WITH the module that DECLARES the instance.
    ///
    /// The owner is what lets a body's free names be qualified before it is
    /// inlined somewhere else: §5.5.2 scopes a body to the module that wrote it,
    /// not to the module it is pasted into. MEASURED: the Prelude's
    /// `show x = __show_int x` inlined into `Main` could not see `__show_int`,
    /// because `Compiler` is reachable from `prelude` and not from `Main`.
    pub fn resolve_method_owned(
        &self,
        method: &str,
        ty_name: &str,
        from: ModuleId,
    ) -> Option<(String, Vec<String>, Expr, ModuleId)> {
        if let Some(cname) = self.class_of_method(method, from) {
            // INSTANCE SELECTION IS GLOBAL (Haskell 2010 §4.3.2: "instance
            // declarations are not named, nor are they part of a module's export
            // list; they are global facts"). A body being inlined from another
            // module must select the SAME instance there, so the lookup asks the
            // registry, not the import graph.
            //
            // MEASURED, and the reason this is not a §5.5.2 visibility question:
            // `instance Eq Double` is declared in the PRELUDE, while the body of
            // `Ord (Array i e)` is written in `Data.Array` and inlined from
            // `RLC.base`; asking with `from = RLC.base` found nothing and the
            // call reported "no instance of `Eq` for type `Double`", which made
            // `compare` over two arrays unusable.
            //
            // The OWNER travels with the body (the module that DECLARED the
            // instance), because that is the scope the body's free names must be
            // qualified in when it is pasted elsewhere.
            // VISIBILITY FIRST, THEN THE REGISTRY (§4.3.2).
            //
            // Instance SELECTION is global — "instance declarations are not
            // named, nor are they part of a module's export list" — but the
            // module asked here is not always the one that USES the instance:
            // a class METHOD's body is inlined from the module that DECLARED the
            // class (`RLC.Classes` for `Ord`), which sits BELOW the Prelude and
            // cannot import it, so a visible-only lookup misses `Eq Double`
            // (MEASURED: `class=Eq from=RLC.Classes`, then "no instance of `Eq`
            // for type `Double`" for `compare` over two arrays).
            //
            // The import-graph answer is kept FIRST because it names the module
            // that declared the instance in the reader's own scope — the scope a
            // body's free names are qualified in. The global registry answers
            // when that scope cannot see it, which is exactly the inlined-body
            // case.
            let owner = self
                .instance_sources(cname.as_str(), ty_name, from)
                .into_iter()
                .find(|(_, info)| info.methods.contains_key(method))
                .map(|(m, _)| m);
            let visible = self.instance_of(cname.as_str(), ty_name, from);
            let instance = visible.or_else(|| self.instance_anywhere(cname.as_str(), ty_name));
            if let Some(instance) = instance {
                if let Some((params, body)) = instance.methods.get(method).cloned() {
                    let owner = owner.unwrap_or(instance.owner);
                    return Some((cname, params, body, owner));
                }
            }
        }
        None
    }

    /// The default body for `method` of `class`, if the class declares one.
    /// Precedence: instance body > default > error.
    pub(crate) fn class_default(
        &self,
        class: &str,
        method: &str,
        from: ModuleId,
    ) -> Option<(Vec<String>, Expr)> {
        self.class_of(class, from)
            .and_then(|c| c.defaults.get(method).cloned())
    }
}

/// The class context a signature declares at its OUTERMOST level, as
/// `(class, type-variable name)` pairs.
///
/// Haskell 2010 §4.1.1 puts the context in one place only: between `::` and the
/// body type (`f :: C v => T`). GHC 9.10.3 spells a context ANYWHERE ELSE
/// (`Int -> C v => Int`, `(C v => Int) -> Int`) as `Illegal qualified type` —
/// that is a `RankNTypes` form, not a Haskell 2010 one. So this deliberately
/// looks through `forall` (which may precede the context, §4.1.1's `forall`
/// form) and STOPS: a `TConstrained` below a `TFunc` is a different construct,
/// and [`context_of`] is not the function that judges it.
///
/// The `TConstrained` inside an argument is still reachable through the ordinary
/// type walk, which is what reports it.
fn context_of(te: &TypeExpr) -> &[(String, String)] {
    match te {
        TypeExpr::TConstrained(cs, _) => cs,
        TypeExpr::TForall(_, inner) => context_of(inner),
        _ => &[],
    }
}

/// The BODY a signature's context constrains: `C v => T` gives `T`, and
/// `forall i. C v => T` gives `T` with the `forall` binder still in place.
///
/// Used with [`mentions_free`] so the ambiguity check asks "does the body
/// mention `v` AS A FREE NAME" — an inner `forall v.` rebinds it and therefore
/// does not count. Measured on GHC 9.10.3: `Ix i => (forall i. i -> i) -> Int`
/// is still rejected, because the binder's `i` is a different variable.
fn sig_body(te: &TypeExpr) -> &TypeExpr {
    match te {
        TypeExpr::TConstrained(_, inner) => sig_body(inner),
        TypeExpr::TForall(_, inner) => sig_body(inner),
        other => other,
    }
}

/// Whether `var` occurs FREE in `te` — i.e. not rebound by a `forall` or by a
/// class context's binder along the way.
fn mentions_free(te: &TypeExpr, var: &str) -> bool {
    match te {
        TypeExpr::TName(n) => n == var,
        TypeExpr::TApp(head, args) => head == var || args.iter().any(|a| mentions_free(a, var)),
        TypeExpr::TFunc(args, ret) => {
            args.iter().any(|a| mentions_free(a, var)) || mentions_free(ret, var)
        }
        // A binder of the SAME name shadows the constraint's variable inside its
        // scope, so a mention there is not a mention of the constrained one.
        TypeExpr::TForall(bound, inner) => {
            !bound.iter().any(|b| b == var) && mentions_free(inner, var)
        }
        TypeExpr::TConstrained(cs, inner) => {
            !cs.iter().any(|(_, v)| v == var) && mentions_free(inner, var)
        }
        TypeExpr::TUnboxedTuple1(a) => mentions_free(a, var),
        TypeExpr::TUnboxedTuple2(a, b) => mentions_free(a, var) || mentions_free(b, var),
        TypeExpr::TUnboxedTuple3(a, b, c) => {
            mentions_free(a, var) || mentions_free(b, var) || mentions_free(c, var)
        }
    }
}

/// The names a type expression reads that its OWN binders do not introduce:
/// a `forall a. …` binds `a`, and a class context `(C v) => …` binds `v`. A
/// synonym declares no type parameters, so every name this returns is free.
fn free_type_names(te: &TypeExpr, bound: &mut Vec<String>, out: &mut Vec<String>) {
    match te {
        TypeExpr::TName(n) => {
            if !bound.iter().any(|b| b == n) {
                out.push(n.clone());
            }
        }
        TypeExpr::TApp(head, args) => {
            if !bound.iter().any(|b| b == head) {
                out.push(head.clone());
            }
            for a in args {
                free_type_names(a, bound, out);
            }
        }
        TypeExpr::TFunc(args, ret) => {
            for a in args {
                free_type_names(a, bound, out);
            }
            free_type_names(ret, bound, out);
        }
        TypeExpr::TForall(vars, inner) => {
            let mark = bound.len();
            bound.extend(vars.iter().cloned());
            free_type_names(inner, bound, out);
            bound.truncate(mark);
        }
        TypeExpr::TConstrained(constraints, inner) => {
            // A context binds the class VARIABLE it constrains (`C v` binds
            // `v`); the class name is a typeclass, not a type.
            let mark = bound.len();
            bound.extend(constraints.iter().map(|(_, v)| v.clone()));
            free_type_names(inner, bound, out);
            bound.truncate(mark);
        }
        TypeExpr::TUnboxedTuple1(a) => free_type_names(a, bound, out),
        TypeExpr::TUnboxedTuple2(a, b) => {
            free_type_names(a, bound, out);
            free_type_names(b, bound, out);
        }
        TypeExpr::TUnboxedTuple3(a, b, c) => {
            free_type_names(a, bound, out);
            free_type_names(b, bound, out);
            free_type_names(c, bound, out);
        }
    }
}

/// Every argument index in a method signature whose type MENTIONS the class
/// variable (`[0, 1]` for `mappend: m -> m -> m`, `[1]` for
/// `pick: Bool -> Tuple2 a a -> Double`). Empty when no argument mentions it (a
/// nullary method such as `mempty: m`).
///
/// Callers select the dispatch selector from these indices: the class variable
/// must be solved from an argument whose signature type constrains it, not just
/// from whichever argument happens to come first.
pub(crate) fn class_var_param_indices(sig: &crate::ast::TypeExpr, class_var: &str) -> Vec<usize> {
    match sig {
        crate::ast::TypeExpr::TConstrained(_, inner) | crate::ast::TypeExpr::TForall(_, inner) => {
            class_var_param_indices(inner, class_var)
        }
        crate::ast::TypeExpr::TFunc(args, _) => args
            .iter()
            .enumerate()
            .filter(|(_, a)| crate::types::infer::type_expr_mentions(a, class_var))
            .map(|(i, _)| i)
            .collect(),
        _ => vec![],
    }
}

/// The index of the first argument in a method signature whose type MENTIONS
/// the class variable (`Tuple2 i i` in `index: Tuple2 i i -> i -> Int`), i.e. the
/// argument whose pattern is unified against the call site's concrete selector
/// type to solve the class variable. `None` when no argument mentions it (a
/// nullary method such as `mempty: m`).
pub(crate) fn class_var_param_pattern(
    sig: &crate::ast::TypeExpr,
    class_var: &str,
) -> Option<usize> {
    class_var_param_indices(sig, class_var).into_iter().next()
}

/// Normalize a value type for instance-head matching: a NEWTYPE application
/// becomes an ordinary constructor application ([`ValueTy::Con`]), with the
/// arguments normalized too. An instance head's pattern is always a constructor
/// application, so a newtype spelling on the value side (`Newtype("Hz")`) is
/// matched as the constructor it names — [`unify_value`] compares variants
/// strictly, so both sides of an instance-head match are normalized first.
///
/// A buffer needs no arm here: a buffer VALUE is already the ordinary
/// application `FixedBuffer elem`, exactly what an instance head converts to, so
/// the two sides are comparable as they stand — there is one representation.
fn normalize_ctor_app(v: &ValueTy) -> ValueTy {
    match v {
        ValueTy::Con(n, owner, args) => {
            ValueTy::Con(*n, *owner, args.iter().map(normalize_ctor_app).collect())
        }
        ValueTy::TyConApp(f, args) => {
            ValueTy::TyConApp(*f, args.iter().map(normalize_ctor_app).collect())
        }
        ValueTy::Thunk(a, r) => ValueTy::thunk(normalize_ctor_app(a), normalize_ctor_app(r)),
        // A dictionary has no constructor application to normalize: it is not
        // an instance head, so it passes through unchanged (its class id is
        // already canonical).
        ValueTy::Dict(class) => ValueTy::Dict(class.clone()),
        other => other.clone(),
    }
}

/// The compile error for a type name nothing declares.
/// The compile error for a type expression whose kind is not `*` where a TYPE
/// is required: the GHC wording, naming the kind and how many arguments are
/// missing.
///
/// `Expecting one more argument to 'Tuple2 Int'; Expected a type, but 'Tuple2 Int'
/// has kind '* -> *'` — the count comes from the kind, so a bare `Tuple2` reports
/// two missing and `Tuple2 Int` one.
fn kind_position_error(
    env: &TypeEnv,
    te: &crate::ast::TypeExpr,
    kind: Kind,
    span: Span,
) -> CompileError {
    let spelling = env.type_expr_spelling(te);
    let missing = kind.arity();
    let noun = if missing == 1 {
        "argument"
    } else {
        "arguments"
    };
    CompileError::Type {
        msg: format!(
            "expecting {missing} more {noun} to `{spelling}`; expected a type, but `{spelling}` \
             has kind `{kind}`"
        ),
        span,
    }
}

fn unknown_type_error(name: &str, span: Span) -> CompileError {
    CompileError::Type {
        msg: format!("unknown type name `{name}`"),
        span,
    }
}

/// The compile error for an unknown type name where no source span is at hand
/// (a name inside a compiler-built signature).
pub(crate) fn unknown_type_name(name: &str) -> CompileError {
    unknown_type_error(name, Span::new(0, 0))
}

/// The compile error for a buffer element the language does not have: it names
/// the requirement, which is the registry's marked element(s) — not a name list
/// duplicated here.
fn wrong_buffer_element_error(env: &TypeEnv, declared: &str, span: Span) -> CompileError {
    let allowed = env.buffer_element_names().join("`, `");
    CompileError::Type {
        msg: format!("wrong buffer element `{declared}`: the only buffer element is `{allowed}`"),
        span,
    }
}

/// Flatten a curried unary-thunk nest into its full argument and result lists.
///
/// The unary value model represents a multi-parameter function as a nest of
/// single-argument thunks (`\a -> \b -> …`), so a call site that applies `n`
/// arguments peels `n` layers. A non-`Thunk`, or a `Thunk` whose single result
/// is not itself a `Thunk`, flattens to itself.
pub fn flatten_thunk(vty: &ValueTy) -> (Vec<&ValueTy>, &ValueTy) {
    let mut args: Vec<&ValueTy> = Vec::new();
    let mut cur = vty;
    while let ValueTy::Thunk(arg, ret) = cur {
        args.push(arg.as_ref());
        cur = ret.as_ref();
    }
    (args, cur)
}

/// Collect the type-variable names an instance head binds: every lowercase
/// name used as a bare type or as an applied head (`Kleisli m` binds `m`,
/// `Tuple2 Int Int` binds nothing).
fn collect_type_app_vars(te: &crate::ast::TypeExpr, out: &mut Vec<String>) {
    use crate::ast::TypeExpr;
    match te {
        TypeExpr::TName(n) | TypeExpr::TApp(n, _) => {
            if n.chars().next().is_some_and(char::is_lowercase) && !out.iter().any(|v| v == n) {
                out.push(n.clone());
            }
            if let TypeExpr::TApp(_, args) = te {
                for a in args {
                    collect_type_app_vars(a, out);
                }
            }
        }
        TypeExpr::TFunc(args, ret) => {
            for a in args {
                collect_type_app_vars(a, out);
            }
            collect_type_app_vars(ret, out);
        }
        TypeExpr::TForall(bound, inner) => {
            for b in bound {
                if !out.iter().any(|v| v == b) {
                    out.push(b.clone());
                }
            }
            collect_type_app_vars(inner, out);
        }
        TypeExpr::TConstrained(constraints, inner) => {
            for (_, v) in constraints {
                if !out.iter().any(|x| x == v) {
                    out.push(v.clone());
                }
            }
            collect_type_app_vars(inner, out);
        }
        TypeExpr::TUnboxedTuple1(a) => collect_type_app_vars(a, out),
        TypeExpr::TUnboxedTuple2(a, b) => {
            collect_type_app_vars(a, out);
            collect_type_app_vars(b, out);
        }
        TypeExpr::TUnboxedTuple3(a, b, c) => {
            collect_type_app_vars(a, out);
            collect_type_app_vars(b, out);
            collect_type_app_vars(c, out);
        }
    }
}

/// Canonical spelling of a concrete value type: `Int`, `Tuple2 Int Int`,
/// `Tuple2 Int (Tuple2 Int Int)`. A nested application is parenthesized so the
/// spelling matches the parser's instance-head rendering
/// ([`TypeEnv::render_type_key`]'s counterpart in `render`).
///
/// This is the INSTANCE-REGISTRY KEY: a `ValueTy` and an `instance C T` head
/// spell a type the same way only if both go through one function, which is why
/// scalars are spelled from [`TypeEnv::scalars`] and not from a private list
/// here.
pub fn value_type_key(env: &TypeEnv, v: &ValueTy) -> Option<String> {
    fn key(env: &TypeEnv, v: &ValueTy) -> Option<String> {
        Some(match v {
            // A buffer's registry key is the CONSTRUCTOR applied to its element
            // — `FixedBuffer Double` — exactly what an `instance Num
            // (FixedBuffer Double)` head renders as. The key therefore
            // distinguishes elements: there is no `Buffer`-spelled key.
            // A dictionary is never a registry key: it is compiler-side
            // evidence of a constraint, not a type an instance is declared for.
            // A dictionary is not a registry key.
            ValueTy::Dict(_) => return None,
            // A polytype is not a registry key: no instance is declared for a
            // forall type.
            ValueTy::Forall(_) => return None,
            // Unboxed tuples are unlifted compiler values; no instance is
            // declared for them.
            ValueTy::UnboxedTuple1(_)
            | ValueTy::UnboxedTuple2(_, _)
            | ValueTy::UnboxedTuple3(_, _, _) => return None,
            ValueTy::Con(n, owner, args) => {
                let head = env.key_spelling(*n, *owner);
                if args.is_empty() {
                    head
                } else {
                    let mut out = head;
                    for a in args {
                        out.push(' ');
                        let nested = matches!(
                            a,
                            ValueTy::Con(_, _, inner)
                                if !inner.is_empty()
                        );
                        if nested {
                            out.push('(');
                        }
                        out.push_str(&key(env, a)?);
                        if nested {
                            out.push(')');
                        }
                    }
                    out
                }
            }
            _ => return None,
        })
    }
    key(env, v)
}

/// A stable ordinal RANK for a value type: a total order over the type FORMS.
///
/// This is the ordering CONTRACT for any code that must put value types in a
/// deterministic order (diagnostic listing, tie-breaking): rank ascending breaks
/// every tie the same way. It is not a type judgement — two distinct types share
/// a rank (`Con("A")` and `Con("B")` are both rank 6), so a rank comparison
/// can give a stable order but can never prove equality.
///
/// Every variant has an EXPLICIT rank (no wildcard), so a new type form must be
/// given one deliberately instead of silently inheriting another form's place
/// in the order. The ranks below are a fixed table: a new form is appended with
/// the next unused rank, so no established ordering is ever reshuffled.
///
/// A dictionary ranks ABOVE every data form: it is a constraint witness, not a
/// value the program's data operations see, so it must never interleave with
/// the data kinds in an ordering.
///
/// Not to be confused with the interpreter's `Value`-level `kind_rank`, which
/// orders runtime VALUES by their representation kind; this one orders TYPES by
/// their form. The two answer different questions and never share a table.
pub fn kind_rank(v: &ValueTy) -> i8 {
    match v {
        // A LIFTED scalar is a data leaf like any other and ranks with them;
        // `Con("Int")`/`Con("Double")` reach the `Con` arm below, which ranks 2.
        // The two entries removed here ranked the retired leaf spelling.
        // A numeric leaf ranks WITH the leaves. Rank 2 is the vacant leaf slot
        // (it belonged to the retired primitive boolean leaf; `Bool` is now
        // `Con("Bool", [])` and ranks as a constructor application). `Integer`
        // fills it rather than appending after `Dict`: a dictionary must rank
        // ABOVE every data form and never interleave with one, so a data leaf
        // can never be given a rank past `Dict`'s 13.
        // Rank 2 is vacant: `Integer` is now `Con("Integer", [])` and ranks as
        // a constructor application, exactly like `Bool`.
        // An unboxed primitive is a LEAF, so it takes the vacant leaf slot
        // (an unlifted payload is not a data form and never interleaves with
        // one).
        ValueTy::Prim(_) => 2,
        // BOTTOM is no data form at all: it never carries a constructor, so it
        // ranks with the leaves and never interleaves with the data kinds. It
        // takes a slot of its own rather than sharing `Prim`'s, because an
        // unboxed value and a never-returning expression are different answers
        // and a diagnostic must be able to tell them apart.
        ValueTy::Bottom => 3,
        // One constructor application, one rank. Rank 8 belonged to the retired
        // second application shape (`App`); the slot stays vacant rather than
        // renumbering every later form, exactly as rank 2 did for the retired
        // primitive boolean leaf.
        ValueTy::Con(..) => 6,
        ValueTy::Con(..) => 7,
        ValueTy::Thunk(..) => 9,
        ValueTy::Var(_) => 10,
        ValueTy::TyConVar(_) => 11,
        ValueTy::TyConApp(..) => 12,
        ValueTy::Dict(_) => 13,
        // A polytype is not a data form either: it ranks above every data
        // form and the dictionary witness, appended at the next unused rank.
        ValueTy::Forall(_) => 14,
        // Unboxed tuples are unlifted compiler-side values, not data forms;
        // each arity takes the next unused rank so the ordering is total and
        // one arity is distinguishable from another.
        ValueTy::UnboxedTuple1(_) => 15,
        ValueTy::UnboxedTuple2(_, _) => 16,
        ValueTy::UnboxedTuple3(_, _, _) => 17,
    }
}

impl Subst {
    /// The creation depth (skolem level) of a type-variable id: the number of
    /// active skolem scopes whose `mark` is at or below `v`. Ids are
    /// monotonically allocated, so this is the depth at which the variable was
    /// created.
    pub fn level_of(&self, v: TypeVarId) -> usize {
        self.skolem_scopes.iter().filter(|s| v >= s.mark).count()
    }

    /// Whether `v` is a RIGID variable: a signature-declared variable or a
    /// skolem created by checking a `forall`. A rigid variable may not unify
    /// with a concrete type or another variable (except itself).
    pub fn is_rigid(&self, v: TypeVarId) -> bool {
        self.rigid_name.contains_key(&v) || self.skolem_name.contains_key(&v)
    }

    /// The diagnostic description of a rigid variable: its provenance (the
    /// signature definition or the checked `forall` context).
    pub fn rigid_label(&self, v: TypeVarId) -> Option<String> {
        if let Some((name, ctx)) = self.skolem_name.get(&v) {
            return Some(format!("`{name}` (bound by {ctx})"));
        }
        if let Some((def, letter)) = self.rigid_name.get(&v) {
            return Some(format!(
                "`{letter}` (bound by the type signature for `{def}`)"
            ));
        }
        None
    }

    /// The union-find representative of a type variable id through
    /// `value_map`, if bound to another variable. Returns `None` when the
    /// variable is unbound or bound to a non-variable.
    pub fn var_rep(&self, v: TypeVarId) -> TypeVarId {
        let mut cur = v;
        let mut seen = std::collections::HashSet::new();
        while seen.insert(cur) {
            match self.value_map.get(&cur) {
                Some(ValueTy::Var(w)) | Some(ValueTy::TyConVar(w)) => cur = *w,
                _ => break,
            }
        }
        cur
    }

    /// Follow the substitution chain for a single value type to its
    /// representative, resolving variables inside `Func` signatures too.
    ///
    /// Bounded by [`MAX_VALUE_RESOLVE_DEPTH`]: a (lowering-bug or
    /// already-rejected) cyclic binding degrades to the unresolved var rather
    /// than overflowing the stack. The occurs-check in `unify_value` rejects
    /// cycles at the source, so this is pure defense-in-depth.
    pub fn resolve_value(&self, t: &ValueTy) -> ValueTy {
        self.resolve_value_depth(t, 0)
    }

    /// Depth-bounded core of [`Self::resolve_value`].
    fn resolve_value_depth(&self, t: &ValueTy, depth: usize) -> ValueTy {
        if depth > MAX_VALUE_RESOLVE_DEPTH {
            return t.clone();
        }
        match t {
            ValueTy::Var(v) => match self.value_map.get(v) {
                Some(inner) => self.resolve_value_depth(inner, depth + 1),
                None => t.clone(),
            },
            ValueTy::TyConVar(v) => match self.value_map.get(v) {
                Some(inner) => self.resolve_value_depth(inner, depth + 1),
                None => t.clone(),
            },
            ValueTy::Thunk(a, r) => ValueTy::thunk(
                self.resolve_value_depth(a, depth + 1),
                self.resolve_value_depth(r, depth + 1),
            ),
            ValueTy::TyConApp(f, args) => {
                // Resolve the head variable; a bound head (a concrete
                // constructor) rewrites the application to `Con(c, args)`.
                let resolved_args: Vec<ValueTy> = args
                    .iter()
                    .map(|a| self.resolve_value_depth(a, depth + 1))
                    .collect();
                let resolved = self.resolve_value_depth(&ValueTy::TyConVar(*f), depth + 1);
                match resolved {
                    // Follow the head var's union-find chain to its
                    // representative. Without this, `TyConApp(10, ..)` with
                    // `10 -> Var(7)` keeps the STALE id 10: `instantiate`
                    // freshens the generalized var 7 but leaves 10 untouched,
                    // severing a monad's parameter↔result link
                    // (`Kleisli m a b -> a -> m b` becomes `Kleisli m' a b ->
                    // a -> m b`), so a result-directed chain never learns its
                    // container.
                    ValueTy::TyConVar(w) => ValueTy::TyConApp(w, resolved_args),
                    ValueTy::Var(w) => ValueTy::TyConApp(w, resolved_args),
                    // A HEAD BOUND TO A PARTIAL APPLICATION KEEPS ITS OWN
                    // ARGUMENTS.
                    //
                    // `w := MyK m` makes `w a` mean `MyK m a` — the bound
                    // head's arguments come FIRST, because the application
                    // supplies the arguments the constructor still wants.
                    // Dropping them (this arm returned `Con(c, resolved_args)`
                    // for any bound head) turned `w a` into `MyK a`, so the
                    // `m` vanished and a class variable over an applied instance
                    // head could never be solved.
                    //
                    // MEASURED: `w := Con(MyK, [Var(20)])` resolved `w a` to
                    // `Con(MyK, [Var(12)])` — `MyK a` — instead of
                    // `Con(MyK, [Var(20), Var(12)])`.
                    ValueTy::Con(c, owner, bound) => {
                        let mut all = bound;
                        all.extend(resolved_args);
                        ValueTy::Con(c, owner, all)
                    }
                    _other => ValueTy::TyConApp(*f, resolved_args),
                }
            }
            ValueTy::Con(name, owner, args) => {
                let resolved: Vec<ValueTy> = args
                    .iter()
                    .map(|a| self.resolve_value_depth(a, depth + 1))
                    .collect();
                ValueTy::Con(*name, *owner, resolved)
            }
            ValueTy::Forall(p) => {
                // The body is resolved through the substitution; the bound ids
                // are freshly allocated and never live inference variables (the
                // rigid-variable rules keep them unbound by an outer map).
                let body = self.resolve_value_depth(&p.body, depth + 1);
                ValueTy::Forall(Box::new(PolyTy {
                    vars: p.vars.clone(),
                    constraints: p.constraints.clone(),
                    body,
                }))
            }
            ValueTy::UnboxedTuple1(a) => {
                ValueTy::UnboxedTuple1(Box::new(self.resolve_value_depth(a, depth + 1)))
            }
            ValueTy::UnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
                Box::new(self.resolve_value_depth(a, depth + 1)),
                Box::new(self.resolve_value_depth(b, depth + 1)),
            ),
            ValueTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
                Box::new(self.resolve_value_depth(a, depth + 1)),
                Box::new(self.resolve_value_depth(b, depth + 1)),
                Box::new(self.resolve_value_depth(c, depth + 1)),
            ),
            _ => t.clone(),
        }
    }
    /// Apply the substitution across a whole type.
    ///
    /// Every channel is a value type (lambda-parameter variables become the
    /// concrete types bound by call-site unification).
    pub fn apply(&self, t: &ArrowTy) -> ArrowTy {
        Ty {
            vty: self.resolve_value(&t.vty),
        }
    }
}

#[cfg(test)]
mod funcsig_tests {
    use super::*;

    #[test]
    fn func_signature_carries_arg_and_result_types() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        // A two-argument function is a NEST: `Double -> Double -> Double`.
        let f = ValueTy::thunk(
            ValueTy::double_ty(&env),
            ValueTy::thunk(ValueTy::double_ty(&env), ValueTy::double_ty(&env)),
        );
        assert_eq!(
            f,
            ValueTy::thunk(
                ValueTy::double_ty(&env),
                ValueTy::thunk(ValueTy::double_ty(&env), ValueTy::double_ty(&env))
            )
        );
        // A one-argument function is NOT the same type.
        let g = ValueTy::thunk(ValueTy::double_ty(&env), ValueTy::double_ty(&env));
        assert_ne!(f, g);
    }
}

#[cfg(test)]
mod builtin_array_sig_tests {
    use super::*;

    /// A module whose import chain reaches every compiler module — the reader a
    /// name query needs (`TypeEnv::signature_of` resolves §5.5.2-style, so a
    /// query from "no module" walks an empty chain).
    fn top_scope(env: &TypeEnv) -> ModuleId {
        env.module_named("RLC.lazy")
            .or_else(|| env.module_named("Prelude"))
            .expect("the compiler registry has a top prelude module")
    }

    /// Navigate a builtin sig entry `forall i e. TFunc(args, ret)` down to its
    /// argument list, panicking on any other shape.
    fn tfunc_args(sig: &crate::ast::TypeExpr) -> &[crate::ast::TypeExpr] {
        match sig {
            crate::ast::TypeExpr::TForall(_, inner) => match inner.as_ref() {
                crate::ast::TypeExpr::TFunc(args, _) => args.as_slice(),
                other => panic!("expected a TFunc under the forall, got {other:?}"),
            },
            other => panic!("expected a TForall sig, got {other:?}"),
        }
    }

    #[test]
    fn array_construction_ops_register_index_typed_signatures() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        // Ask from a module with an IMPORT CHAIN: `signature` resolves a name
        // the way §5.5.2 requires, so a query from "no module" walks nothing
        // and finds nothing. `top_scope` is the chain's top, which reaches the
        // module that declares these builtins.
        let from = top_scope(&env);
        for name in ["arrayFromAssocs", "arraySeed"] {
            // The signature lives on the DECLARATION, which is a `Builtin`
            // (`Compiler` assembles these in Rust — there is no written
            // `foreign`/signature line). `value_decl` is the one name→body
            // lookup, so it is what a reader uses here too.
            let sig = match env.value_decl(name, from).map(|(_, d)| d) {
                Some(crate::ast::Decl::Foreign { sig, .. }) => sig.clone(),
                other => panic!("{name} must be a declared builtin, got {other:?}"),
            };
            let sig = &sig;
            let args = tfunc_args(sig);
            // `(bounds, size, init/assocs)`: the SIZE is a separate `Int`, as
            // `Data.Array.Base` hands `unsafeArray` a `[(Int, e)]` plus the
            // extent it computed in the language.
            assert_eq!(args.len(), 3, "{name} takes (bounds, size, init/assocs)");
            // Arg 0 is the bounds pair `Tuple2 i i`.
            assert!(
                matches!(&args[0], crate::ast::TypeExpr::TApp(n, inner)
                    if n == "Tuple2" && inner.len() == 2),
                "{name}: first argument must be the `Tuple2 i i` bounds"
            );
        }
        // arrayFromAssocs's THIRD argument is the index-typed assoc list.
        let sig = match env.value_decl("arrayFromAssocs", from).map(|(_, d)| d) {
            Some(crate::ast::Decl::Foreign { sig, .. }) => sig.clone(),
            other => panic!("arrayFromAssocs must be a declared builtin, got {other:?}"),
        };
        let sig = &sig;
        let args = tfunc_args(sig);
        assert!(
            matches!(
                &args[2],
                crate::ast::TypeExpr::TApp(n, inner)
                    if n.as_str() == crate::types::ty::LIST_TY && inner.len() == 1
                        && matches!(&inner[0], crate::ast::TypeExpr::TApp(p, el)
                            if p == "Tuple2" && el.len() == 2)
            ),
            "arrayFromAssocs: second argument must be `List (Tuple2 i e)`, got {:?}",
            args[1]
        );
    }

    #[test]
    fn array_update_accum_signatures_take_flat_offsets() {
        // `arrayUpdate`/`arrayAccum` take FLAT `(Int offset, value)`
        // associations: `Data.Array` computes each offset in the language with
        // `checkedOffset` (`Ix.index`), and the interpreter resolves no index
        // shape. An index-typed `List (Tuple2 i e)` signature contradicts the
        // contract (and is rejected once `i` is a rigid signature variable).
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let from = top_scope(&env);
        for name in ["arrayUpdate", "arrayAccum"] {
            let sig = match env.value_decl(name, from).map(|(_, d)| d) {
                Some(crate::ast::Decl::Foreign { sig, .. }) => sig.clone(),
                other => panic!("{name} must be a declared builtin, got {other:?}"),
            };
            let sig = &sig;
            let args = tfunc_args(sig);
            let assoc_idx = if name == "arrayUpdate" { 1 } else { 2 };
            assert!(
                matches!(
                    &args[assoc_idx],
                    crate::ast::TypeExpr::TApp(n, inner)
                        if n.as_str() == crate::types::ty::LIST_TY && inner.len() == 1
                            && matches!(&inner[0], crate::ast::TypeExpr::TApp(p, el)
                                if p == "Tuple2" && el.len() == 2
                                    && matches!(&el[0], crate::ast::TypeExpr::TName(t)
                                        if t == "Int"))
                ),
                "{name}: association list must be flat `List (Tuple2 Int e)`, got {:?}",
                args[assoc_idx]
            );
        }
    }
}

#[cfg(test)]
mod hkt_value_ty_tests {
    use super::*;

    #[test]
    fn app_constructs() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let t = ValueTy::builtin_ty(
            &env,
            crate::types::ty::LIST_TY,
            vec![ValueTy::double_ty(&env)],
        );
        assert!(matches!(t, ValueTy::Con(..)));
    }

    #[test]
    fn bool_is_a_declared_data_type_and_string_is_a_leaf() {
        // `Bool` is an ordinary declared sum type: `Data("Bool", [])`, exactly
        // like `Maybe`/`Either`. It is NOT a primitive value type.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        assert_eq!(ValueTy::bool_ty(&env), ValueTy::bool_ty(&env));
        assert_ne!(ValueTy::bool_ty(&env), ValueTy::double_ty(&env));
        assert_ne!(ValueTy::string_ty(&env), ValueTy::bool_ty(&env));
    }

    #[test]
    fn vty_of_name_resolves_bool_as_data_and_string_as_a_leaf() {
        // `String` is a primitive leaf, so a `data` field of type `String` must
        // stay `ValueTy::String` (it unifies with string literals). `Bool` is
        // the Prelude's declared sum type, so its name resolves to the
        // zero-argument `Data` application the prelude registered.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        assert_eq!(env.vty_of_name_in("Bool", 4), Some(ValueTy::bool_ty(&env)));
        assert_eq!(
            env.vty_of_name_in("String", 4),
            Some(ValueTy::string_ty(&env))
        );
        // `Double` and `Int` are `data` with one constructor each over an
        // unlifted payload (`data Int = I# Int#`, GHC's own declaration), so a
        // NAME resolves to the application — `Con("Double", [])` — exactly as
        // `Bool` and `Integer` do. `ValueTy::double_ty(&env)`/`Int` are the same lifted
        // types under the compiler's internal leaf spelling, not other types.
        assert_eq!(
            env.vty_of_name_in("Double", 4),
            Some(ValueTy::double_ty(&env))
        );
        assert_eq!(env.vty_of_name_in("Int", 4), Some(ValueTy::int_ty(&env)));
        // `Integer` is a DECLARED SUM type (Haskell 2010 §6.4 / GHC's own
        // declaration): its name denotes `Con("Integer", [])`, registered by the
        // prelude's `Decl::Sum` path, and NOT a scalar leaf.
        let integer_ty = env.vty_of_name_in("Integer", 4).expect("Integer is a type");
        assert!(
            env.is_integer_ty(&integer_ty),
            "Integer must be Con(\"Integer\", []), got {integer_ty:?}"
        );
        // A name nothing declares is not a type (Haskell 2010 §3.1): a
        // phantom `Data("Word8", [])` would make `f :: Word8 -> Word8`
        // typecheck over a type no value can inhabit.
        assert_eq!(env.vty_of_name_in("Word8", 4), None);
        assert_eq!(env.vty_of_name_in("Void", 4), None);
        assert_eq!(env.vty_of_name_in("()", 4), Some(ValueTy::unit_ty(&env)));
    }

    #[test]
    fn the_prelude_and_builtin_catalog_pass_their_own_name_check() {
        // The prelude declares `World`, `STState`, `STRef`, `STArray`, `ST`,
        // `IO`, `InputStream`, `OutputStream`, `Kleisli`, and the
        // catalog adds its record types. Every one of them MUST resolve through
        // the same registry a program's names do — otherwise the prelude would
        // be a second, privileged name space and `World` would be a type only
        // by accident.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        for name in [
            "World",
            "STRef",
            "STArray",
            "ST",
            "IO",
            "InputStream",
            "OutputStream",
            "Kleisli",
            "Tape",
            // `Buffer` is a CLASS, not a type name, so it is not in this list:
            // a buffer value's type is `FixedBuffer Double`, and GHC rejects a
            // type synonym and a class under one spelling (`Multiple
            // declarations of 'Buffer'`).
            "FixedBuffer",
            "EqBand",
            "EqConfig",
        ] {
            assert!(
                env.is_type_name(name),
                "prelude/catalog type `{name}` must be a registry entry"
            );
        }
        // The prelude's Buffer instances name `FixedBuffer a` where `f32` is a
        // type VARIABLE, so the prelude's own name use is exactly what the
        // program-level rule permits.
        assert_eq!(env.type_entry("f32"), Some(TypeEntry::Variable));
        // And the prelude's declarations pass the program-level check verbatim:
        // every name it mentions is registered, including forward references
        // inside one prelude text (the whole text is registered before the
        // check would run for a program).
        assert_eq!(
            env.type_ctor_arity("Kleisli"),
            Some(3),
            "Kleisli m a b has arity 3"
        );
        assert_eq!(env.type_ctor_arity("ST"), Some(2));
        assert_eq!(env.type_ctor_arity("World"), Some(0));

        // The strongest form of the same guarantee: the prelude TEXT passes the
        // program-level name check verbatim. If a prelude declaration ever
        // mentions a name the registry does not carry, this fails — which is
        // exactly the "rejecting undeclared names broke a prelude declaration"
        // failure mode, caught here instead of at a user's first compile.
        let text = PRELUDE_COMPLETE.concat();
        let toks = crate::lexer::tokenize(&text).unwrap();
        let prog = crate::parser::parse(&toks, text.as_bytes()).unwrap();
        // The prelude is a MODULE, and the check reads from it.
        let prelude = env
            .module_named("Prelude")
            .expect("the prelude module exists");
        env.validate_type_names(&prog.decls, prelude)
            .expect("the prelude must pass the same name check a program does");

        let toks = crate::lexer::tokenize(BUILTIN_FOREIGN_DECLS).unwrap();
        let prog = crate::parser::parse(&toks, BUILTIN_FOREIGN_DECLS.as_bytes()).unwrap();
        let catalog = env
            .module_named("Rill")
            .expect("the FFI catalog module exists");
        env.validate_type_names(&prog.decls, catalog)
            .expect("the builtin catalog must pass the same name check a program does");
    }

    #[test]
    fn match_ctor_pattern_rejects_extra_pattern_args() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let mut subst = Subst::default();
        // Pattern `f a b` (two type args) against `App(crate::types::ty::LIST_TY, [Double])`
        // (one slot): the extra `b` slot must reject the match.
        let pat = ValueTy::Con(env.intern("f"), 0, vec![ValueTy::Var(0), ValueTy::Var(1)]);
        let concrete = ValueTy::builtin_ty(
            &env,
            crate::types::ty::LIST_TY,
            vec![ValueTy::double_ty(&env)],
        );
        assert_eq!(
            env.match_ctor_pattern("f", &pat, &concrete, &mut subst),
            None
        );
    }

    #[test]
    fn match_ctor_pattern_matches_consumed_pattern_args() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let mut subst = Subst::default();
        // `f a` (one arg) against a List (one slot) matches.
        let pat = ValueTy::Con(env.intern("f"), 0, vec![ValueTy::Var(0)]);
        let concrete = ValueTy::builtin_ty(
            &env,
            crate::types::ty::LIST_TY,
            vec![ValueTy::double_ty(&env)],
        );
        assert_eq!(
            env.match_ctor_pattern("f", &pat, &concrete, &mut subst),
            Some(crate::types::ty::LIST_TY.to_string())
        );
        // `f a b` (two args) against a Tuple2 (two slots) matches.
        let pat2 = ValueTy::Con(env.intern("f"), 0, vec![ValueTy::Var(1), ValueTy::Var(2)]);
        let concrete2 = ValueTy::builtin_ty(
            &env,
            "Tuple2",
            vec![ValueTy::double_ty(&env), ValueTy::int_ty(&env)],
        );
        assert_eq!(
            env.match_ctor_pattern("f", &pat2, &concrete2, &mut subst),
            Some("Tuple2".to_string())
        );
    }
}

#[cfg(test)]
mod channel_tests {
    use super::*;

    #[test]
    fn buffer_is_an_ordinary_value_type() {
        // Linear lambda model: no Channel/Rate — a signal is just a buffer value
        // type, which CARRIES its element.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let sig = ValueTy::buffer_ty(&env, ValueTy::double_ty(&env));
        let val = ValueTy::Con(env.intern("Point"), 0, vec![]);
        assert_eq!(sig, ValueTy::buffer_ty(&env, ValueTy::double_ty(&env)));
        assert_ne!(sig, val);
        // The element is part of the type: a different element is a different
        // type.
        assert_ne!(sig, ValueTy::buffer_ty(&env, ValueTy::int_ty(&env)));
    }

    #[test]
    fn apply_preserves_value_types() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let s = Subst::default();
        let t = ArrowTy::value(ValueTy::int_ty(&env));
        let r = s.apply(&t);
        assert_eq!(r.vty, ValueTy::int_ty(&env));
    }
}

#[cfg(test)]
mod ctor_table_tests {
    use super::*;

    #[test]
    fn builtin_ctor_kinds_and_arities() {
        // The builtin container table itself, and — through it —
        // `type_ctor_arity`, the ONE arity answer every caller reads.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        assert_eq!(env.type_ctor_arity(crate::types::ty::LIST_TY), Some(1)); // elem
        assert_eq!(env.type_ctor_arity("Maybe"), Some(1));
        // Haskell 2010 §6.3 declares no `Map` and no `Set`. They used to be
        // seeded here, and `insert` then had to mean two different operations
        // depending on how many arguments it saw. Measured: with the seed gone
        // this answers `None`, which is the honest answer — a name no module
        // declares is not a type.
        assert_eq!(env.type_ctor_arity("Set"), None);
        assert_eq!(env.type_ctor_arity("Map"), None);
        assert_eq!(env.type_ctor_arity("Tuple2"), Some(2));
        assert_eq!(env.type_ctor_arity("Either"), Some(2));
        assert_eq!(env.type_ctor_arity("Array"), Some(2)); // i e
        assert_eq!(env.type_ctor_arity("Nope"), None);
        // `STArray` is a PRELUDE declaration, not a seeded name: listing it in
        // the seed table too gave one name TWO owners, which §5.5.2 reports as
        // `Ambiguous occurrence` at the use. `Tape` IS a compiler-supplied
        // container constructor (`RLC.base`), declared in
        // [`BUILTIN_CTOR_KINDS`] beside `FixedBuffer`.
        assert_eq!(env.type_ctor_arity("STArray"), Some(3));
        assert_eq!(env.type_ctor_arity("Tape"), Some(1));
    }

    #[test]
    fn builtin_shapes_are_acyclic() {
        // The injected Maybe/Tuple2/Either shapes must satisfy the v1 acyclicity
        // contract (the arena-capacity bound depends on it).
        TypeEnv::with_builtins_mode(crate::mode::Mode::default())
            .check_acyclic()
            .unwrap();
    }

    #[test]
    fn instance_head_arity_is_expressed_as_a_kind() {
        // The instance-head check answers in KINDS now: a head's remaining
        // argument count is its kind, applied to the arguments it binds. The
        // former `instance_head_arity` helper is gone — one answer, not two.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        // `Tuple2 a` — total 2, one bound ⇒ `* -> *` remaining.
        assert_eq!(env.kind_of("Tuple2"), Some(Kind::of_arity(2)));
        assert_eq!(
            env.kind_of("Tuple2").and_then(|k| k.applied_to(1)),
            Some(Kind::of_arity(1))
        );
        // `List a` — total 1, one bound ⇒ fully applied (`*`).
        assert_eq!(
            env.kind_of(crate::types::ty::LIST_TY)
                .and_then(|k| k.applied_to(1)),
            Some(Kind::TYPE)
        );
        // Unknown constructor: no kind at all.
        assert_eq!(env.kind_of("Nope"), None);
    }
}

#[cfg(test)]
mod eq_ord_tests {
    use super::*;

    /// The WIDEST reading scope the compiler's own registry builds.
    ///
    /// `with_builtins` compiles a chain of real modules and stops there — the
    /// program module (`Main`, Haskell 2010 §5.1) is created only when a
    /// program is compiled. `lazy-prelude` sits at the top of that chain and
    /// imports `prelude`, which imports `primitives` and `Compiler`, so it can
    /// name everything a program's implicit import reaches.
    fn top_scope(env: &TypeEnv) -> ModuleId {
        env.module_named("RLC.lazy")
            .or_else(|| env.module_named("Prelude"))
            .expect("the compiler registry has a top prelude module")
    }

    #[test]
    fn builtin_eq_ord_registered_and_derived() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        // A declaration is OWNED, so the test declares its own record in its own
        // module instead of writing a flat table. `List` comes from the prelude's
        // text, and `derive_eq_ord` must cover it without a second declaration.
        let test_mod = env.begin_named_module("EqOrdTest");
        env.bind(
            "Point",
            test_mod,
            NameKind::Sum {
                data: DataInfo::Data(vec![ConstructorInfo {
                    name: "Point".to_string(),
                    fields: vec![ConstructorField {
                        name: Some("x".to_string()),
                        ty: ValueTy::double_ty(&env),
                        strict: false,
                    }],
                }]),
                arity: 0,
            },
        )
        .expect("Point binds");
        // A type derives `Eq`/`Ord` only when its DECLARATION asks (Haskell 2010
        // §4.3.3), so the clause is part of the module's bodies.
        env.modules
            .get_mut(&test_mod)
            .expect("the test module exists")
            .bodies
            .push(Decl::Data {
                module: test_mod,
                name: "Point".to_string(),
                tyvars: vec![],
                ctors: vec![],
                deriving: vec!["Eq".to_string(), "Ord".to_string()],
                span: Span::new(0, 0),
            });
        env.derive_eq_ord();
        let main = top_scope(&env);
        assert!(env.class_of("Eq", main).is_some());
        assert!(env.class_of("Ord", main).is_some());
        // Read through OWNERSHIP: each type's instance lives in the module that
        // declares the type, and `top_scope` reaches all of them.
        let ord = |n: &str| env.instance_of("Ord", n, main).is_some();
        assert!(ord("Double"));
        assert!(ord("Int"));
        assert!(ord("Bool"));
        // `String` is `[Char]`: its `Ord` is the LIST instance, keyed by the
        // constructor like every other instance (§4.3.2 forbids naming the
        // element in a head).
        assert!(ord(crate::types::ty::LIST_TY));
        // `Point` is `EqOrdTest`'s declaration, so its instance is read from
        // there — that is what ownership means.
        assert!(env.instance_of("Ord", "Point", test_mod).is_some());
        assert!(ord(crate::types::ty::LIST_TY));
        assert!(!ord("Thunk"), "Thunk has no derived Ord");
    }

    #[test]
    fn opaque_handles_get_no_derived_instance() {
        // An OPAQUE declaration names a HANDLE — a world/state token, a cell, a
        // stream. There is nothing structural to compare, and GHC derives no
        // `Eq`/`Ord` for such a type, so the seed must skip it. Every name here
        // is `DataInfo::Opaque` in the prelude.
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let main = top_scope(&env);
        env.derive_eq_ord();
        for handle in ["World", "STRef", "STArray", "InputStream", "OutputStream"] {
            assert!(
                env.is_handle(handle, main),
                "`{handle}` must be a HANDLE declaration for this test to mean anything"
            );
            assert!(
                env.instance_of("Eq", handle, main).is_none(),
                "`{handle}` is a handle: no derived Eq"
            );
            assert!(
                env.instance_of("Ord", handle, main).is_none(),
                "`{handle}` is a handle: no derived Ord"
            );
        }
        // Control: a RECORD and a SUM still derive, so the exclusion is about
        // the declaration's shape and not about dropping data types wholesale.
        let catalog = env.module_named("Rill").expect("the catalog");
        assert!(matches!(
            env.data_of("EqBand", catalog),
            Some(DataInfo::Data(_))
        ));
        assert!(matches!(env.data_of("Bool", main), Some(DataInfo::Data(_))));
        assert!(env.instance_of("Eq", "EqBand", catalog).is_some());
        assert!(env.instance_of("Ord", "Bool", main).is_some());
    }

    #[test]
    fn generated_tuple_show_body_survives_a_small_caller_stack_and_is_cached() {
        // A wide tuple's generated `show` body is a deeply nested `(++)`
        // chain. Parsing it must not depend on the caller's
        // stack budget, and a second request for the same generated text must
        // return the cached parsed body rather than lexing/parsing it again.
        let (first, second) = std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| {
                let text = format!(
                    "instance C a where {{ {} }}; main = ();",
                    tuple_show_body(crate::types::ty::TUPLE_MAX_ARITY)
                );
                (
                    cached_generated_instance(text.clone(), 1),
                    cached_generated_instance(text, 1),
                )
            })
            .expect("spawn small-stack caller")
            .join()
            .expect("generated body parsing must not overflow the caller stack");
        assert!(first.is_some(), "the generated tuple show body must parse");
        assert_eq!(first, second, "a cached body must equal the first parse");
    }

    #[test]
    fn an_explicit_instance_is_not_overwritten() {
        // The seed inserts only when the key is absent: a program's own
        // `instance Ord World` (however unusual) or a hand-written instance for
        // a comparable type must survive `derive_eq_ord`.
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let compiler = env
            .module_named(COMPILER_MODULE)
            .expect("the Compiler module");
        env.symbols
            .entry(compiler)
            .or_default()
            .instances
            .entry("Ord".to_string())
            .or_default()
            .insert(
                "Double".to_string(),
                InstanceInfo {
                    class: "Ord".to_string(),
                    head: crate::ast::TypeExpr::TName("Double".to_string()),
                    ty: "Double".to_string(),
                    constraints: vec![],
                    head_args: vec![],
                    // One concrete type, never a quantified head.
                    head_quantified: false,
                    methods: HashMap::new(),
                    primitive: false,
                    from_prelude: false,
                    owner: compiler,
                },
            );
        env.derive_eq_ord();
        assert!(
            !env.instance_of("Ord", "Double", compiler)
                .expect("the explicit instance is still there")
                .primitive,
            "the explicit instance must not be replaced by the derived marker"
        );
    }
}

#[cfg(test)]
mod module_import_tests {
    use super::*;

    #[test]
    fn the_complete_prelude_carries_all_of_section_9() {
        // THE CONTRACT: `Mode::Complete` is Haskell 2010 proper, so EVERY §9
        // definition a program can see must be there. The four functions below
        // are the ones whose bodies need recursion; they were in a SECOND module
        // (`RLC.lazy`) that a Complete program imported implicitly, which is
        // what leaked a compiler-internal module into user scope (measured:
        // `Ambiguous[T, RLC.base]` for a user `Tuple2`).
        let env = TypeEnv::with_builtins_mode(Mode::Complete);
        let bodies = env.compiler_module_bodies();
        for name in ["from", "take", "drop", "reverse"] {
            assert!(
                bodies.iter().any(|d| d.name() == name),
                "Complete is Haskell 2010: `{name}` must be defined"
            );
        }
    }

    #[test]
    fn the_strict_prelude_is_the_shortened_one() {
        // Strict is a rill EXTENSION: its hard-real-time contract bans recursion,
        // so the four §9 functions that cannot be written without it are ABSENT.
        // That absence is the whole difference between the two Preldes, and it
        // is a property of the MODE — not a second module and not an exemption
        // from `check_recursion`.
        let strict = TypeEnv::with_builtins_mode(Mode::Realtime);
        let complete = TypeEnv::with_builtins_mode(Mode::Complete);
        let has = |e: &TypeEnv, n: &str| e.compiler_module_bodies().iter().any(|d| d.name() == n);
        for name in ["from", "take", "drop", "reverse"] {
            assert!(!has(&strict, name), "Strict must not define `{name}`");
            assert!(has(&complete, name), "Complete must define `{name}`");
        }
        // …and there is NO second module in either environment: one `prelude`,
        // whose content the mode selects.
        assert!(strict.module_named("RLC.lazy").is_none());
        assert!(complete.module_named("RLC.lazy").is_none());
    }
}

#[cfg(test)]
mod seeded_tier_tests {
    use super::*;

    /// The `Compiler` module is the ONE owner of every seeded name.
    fn compiler(env: &TypeEnv) -> ModuleId {
        env.modules
            .iter()
            .find(|(_, m)| m.name == COMPILER_MODULE)
            .map(|(id, _)| *id)
            .expect("the Compiler module exists")
    }

    #[test]
    fn a_seeded_shape_is_the_compiler_modules_declaration() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        let c = compiler(&env);
        // `Tuple2` is a DECLARATION of one module, so it has an OWNER and
        // therefore a PATH (`Compiler.Tuple2`). A name with no owner cannot be
        // compared across a compilation-unit boundary, and `<module>.<name>` is
        // the entity identity (Haskell 2010 §5.5.2).
        assert!(
            env.declared_in(c, "Tuple2", NameSpace::TyCon).is_some(),
            "`Tuple2` belongs to Compiler, got modules {:?}",
            env.modules.values().map(|m| &m.name).collect::<Vec<_>>()
        );
        assert_eq!(env.arity_of("Tuple2", c), Some(2), "`Tuple2 a b` takes two");
        assert!(
            matches!(
                env.resolve("Tuple2", NameSpace::TyCon, c),
                Resolution::Declared(_)
            ),
            "and it RESOLVES as a declaration, not as an ownerless tier"
        );
    }

    #[test]
    fn a_collection_seeded_name_has_no_shape() {
        // `Set`/`Map` USED to be seeded here as arity-only names with an
        // `Opaque` shape. They are no longer part of the language (Haskell 2010
        // §6.3 has neither), so the tier must answer "no such type" — the
        // distinction this test exists for is now carried by `STRef`, a real
        // opaque handle declared by the Prelude's own text.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        let c = compiler(&env);
        assert_eq!(env.arity_of("Set", c), None, "`Set` is not a type any more");
        assert_eq!(env.arity_of("Map", c), None, "`Map` is not a type any more");
        assert!(
            env.data_of("Set", c).is_none(),
            "a removed type has no shape at all — not even `Opaque`"
        );
    }

    #[test]
    fn an_opaque_seeded_handle_keeps_its_arity() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        // `STRef` is declared by the PRELUDE's own text (`data STRef s a;`),
        // which is compiled AFTER the `Compiler` module is filled. So its arity
        // is the PRELUDE's answer, reached through the import chain.
        let prelude = env
            .modules
            .iter()
            .find(|(_, m)| m.name == "Prelude")
            .map(|(id, _)| *id)
            .expect("the prelude module exists");
        let c = compiler(&env);
        assert_eq!(
            env.arity_of("STRef", prelude),
            Some(2),
            "STRef is an opaque handle of arity 2, declared by the prelude"
        );
        assert!(
            env.declared_in(c, "STRef", NameSpace::TyCon).is_none(),
            "STRef must NOT be a seeded name: the seeded tier holds only what NO \
             module declares, and a module declares this one"
        );
        // The OWNER moved with the family: GHC keeps `STRef` in
        // `ghc-internal:GHC.Internal.STRef` (`:info STRef`), not in the Prelude,
        // and rill keeps it in `RLC.Internal.ST`.
        let internal_st = env
            .modules
            .iter()
            .find(|(_, m)| m.name == "RLC.Internal.ST")
            .map(|(id, _)| *id)
            .expect("RLC.Internal.ST exists");
        assert!(
            env.declared_in(internal_st, "STRef", NameSpace::TyCon)
                .is_some(),
            "RLC.Internal.ST owns STRef"
        );
        assert!(
            env.declared_in(prelude, "STRef", NameSpace::TyCon)
                .is_none(),
            "the Prelude re-exports STRef; it does not declare it"
        );
    }

    #[test]
    fn a_seeded_signature_resolves_through_the_chain() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        let c = compiler(&env);
        assert!(
            env.signature_of("stdout", c).is_some(),
            "`stdout` is a seeded signature and resolves like any declaration"
        );
    }

    #[test]
    fn the_seeded_tier_is_disjoint_from_declarations() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let c = compiler(&env);
        // The invariant: a name is seeded ONLY because no module declared it at
        // seeding time. Measured drift was `STArray` and `Tape`, each listed in
        // `ctor_kinds` AND declared by the prelude's text — one name, two
        // owners, which §5.5.2 reports as `Ambiguous occurrence` at the use.
        // With both removed from `ctor_kinds` the two tiers are disjoint.
        let seeded: Vec<(String, NameSpace)> = env.symbols[&c].declared.keys().cloned().collect();
        let mut collisions: Vec<String> = Vec::new();
        for (id, syms) in &env.symbols {
            if *id == c {
                continue;
            }
            for name in &seeded {
                if syms.declared.contains_key(name) {
                    collisions.push(format!("{} also in m{id}", name.0));
                }
            }
        }
        collisions.sort();
        assert!(
            collisions.is_empty(),
            "the seeded tier must be disjoint from every declaration, got {collisions:?}"
        );
    }
}

#[cfg(test)]
mod resolution_tests {
    use super::*;

    #[test]
    fn two_declarations_of_one_name_in_one_module_is_still_an_error() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        env.begin_named_module("Test");
        env.bind("X", 1, NameKind::Handle { arity: 0 })
            .expect("the first declaration is fine");
        let err = env.bind("X", 1, NameKind::Handle { arity: 0 });
        assert!(
            err.is_err(),
            "Haskell 2010 §4.4.1: one declaration list declares a name once"
        );
    }

    #[test]
    fn a_capability_is_ambiguous_with_a_declaration_of_the_same_name() {
        // The seeded tier is NO special case: it is another module's
        // declaration, so a local declaration of the same name makes a USE
        // ambiguous exactly as any other import would.
        //
        // MEASURED on GHC 9.10.3, the two programs differ only in MENTIONING
        // the name:
        //
        //     data Tuple2 = MyPair Double                       -- never mentioned
        //     main = putStrLn "x"                               -> compiles
        //
        //     data Tuple2 = MyPair Double
        //     p :: Tuple2 -> Double                             -- MENTIONED
        //     p (MyPair d) = d                                  -> Ambiguous (only
        //       when GHC.Tuple is imported; without it `Tuple2` is free and the
        //       declaration is the only entity)
        //
        // §5.5.2: a name is an error only when it is MENTIONED, and then it must
        // have exactly one binding. Two reachable entities is the ambiguity.
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        let c = env
            .modules
            .iter()
            .find(|(_, m)| m.name == COMPILER_MODULE)
            .map(|(id, _)| *id)
            .expect("the Compiler module exists");
        let m = env.begin_module_with_imports("Test", &[c]);
        env.bind(
            "Tuple2",
            m,
            NameKind::Sum {
                data: DataInfo::Data(vec![]),
                arity: 0,
            },
        )
        .expect("bind a user Tuple2");
        match env.resolve("Tuple2", NameSpace::TyCon, m) {
            Resolution::Ambiguous(routes) => assert!(
                routes.iter().any(|b| b.module == m) && routes.iter().any(|b| b.module == c),
                "both the local and the seeded declaration are reachable"
            ),
            Resolution::Declared(b) => panic!(
                "the local `Tuple2` must not shadow the seeded one: a USE is \
                 ambiguous, but this resolved to module {}",
                b.module
            ),
            Resolution::Unknown => panic!("`Tuple2` must be reachable"),
        }
    }

    #[test]
    fn two_declaration_routes_to_one_entity_resolve_to_that_entity() {
        // Haskell 2010 §5.5.2, the Report's `d` example: the same entity via two
        // routes is ONE answer.
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        // A module of this test's OWN, and a name no compiler module declares:
        // every module now implicitly imports the compiler's modules, so
        // `Ratio` would be a DISTINCT second entity (the real prelude declares
        // it) and the use would legitimately be ambiguous.
        let lib = env.begin_named_module("Lib");
        env.bind("OnlyHere", lib, NameKind::Handle { arity: 1 })
            .expect("bind Lib's OnlyHere");
        let main = env.begin_named_module("Main");
        env.add_import(main, lib);
        assert!(
            matches!(
                env.resolve("OnlyHere", NameSpace::TyCon, main),
                Resolution::Declared(_)
            ),
            "one entity behind one import route is not ambiguous"
        );
    }

    #[test]
    fn two_distinct_declarations_are_ambiguous() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        let a = env.begin_named_module("A");
        env.bind("X", a, NameKind::Handle { arity: 0 })
            .expect("bind A.X");
        let b = env.begin_named_module("B");
        env.bind("X", b, NameKind::Handle { arity: 0 })
            .expect("bind B.X");
        let m = env.begin_named_module("Main");
        env.add_import(m, a);
        env.add_import(m, b);
        assert!(
            matches!(
                env.resolve("X", NameSpace::TyCon, m),
                Resolution::Ambiguous(_)
            ),
            "two DISTINCT entities are ambiguous at the use"
        );
    }

    #[test]
    fn a_declaration_of_an_imported_name_makes_every_use_ambiguous() {
        // MEASURED on GHC 9.10.3, and the two programs differ ONLY in whether
        // the clashed name is MENTIONED:
        //
        //     data Maybe = LocalMaybe                              -- never mentioned
        //     main = print (case LocalMaybe of LocalMaybe -> 1)
        //       -> compiles (exit 0, prints 1)
        //
        //     data Maybe = LocalMaybe
        //     f :: Maybe -> Int                                    -- MENTIONED
        //     f LocalMaybe = 1
        //       -> Ambiguous occurrence 'Maybe'
        //            either 'Prelude.Maybe' … or 'Main.Maybe'
        //
        // §5.5.2 is explicit that this is not an error until the name is used
        // ("It is not an error for there to exist names that cannot be so
        // resolved, provided that the program does not mention those names"),
        // and §5.6.2 names the escape hatch for Prelude names: `hiding`.
        //
        // An earlier reading concluded "a local declaration SHADOWS what it
        // imports" from the FIRST program alone; that program compiled because
        // the name was never mentioned, not because local beat imported.
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        let c = env
            .modules
            .iter()
            .find(|(_, m)| m.name == COMPILER_MODULE)
            .map(|(id, _)| *id)
            .expect("the Compiler module exists");
        let m = env.begin_module_with_imports("Main", &[c]);
        env.bind("Maybe", m, NameKind::Handle { arity: 1 })
            .expect("a colliding declaration is LEGAL");
        // BOTH routes are reachable, so a USE has no single entity: that is
        // exactly `Ambiguous`, and it is what GHC reports above. Declaration
        // alone is legal (the first program), which is why this is a property
        // of RESOLUTION and not of binding.
        match env.resolve("Maybe", NameSpace::TyCon, m) {
            Resolution::Ambiguous(routes) => assert_eq!(
                routes.len(),
                2,
                "the local declaration and the import are two distinct entities"
            ),
            Resolution::Declared(b) => panic!(
                "a local declaration does not shadow an import: GHC reports \
                 `Ambiguous occurrence 'Maybe'` as soon as the name is USED, but \
                 this resolved to one entity in module {}",
                b.module
            ),
            Resolution::Unknown => panic!("`Maybe` must be reachable"),
        }
    }
}

#[cfg(test)]
mod arity_tests {
    use super::*;

    #[test]
    fn a_declared_shape_carries_its_arity_on_the_kind() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        env.begin_named_module("Test");
        env.bind(
            "Box",
            1,
            NameKind::Sum {
                data: DataInfo::Data(vec![]),
                arity: 1,
            },
        )
        .expect("bind");
        assert_eq!(env.arity_of("Box", 1), Some(1));
    }

    #[test]
    fn an_opaque_declaration_carries_its_arity() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        env.begin_named_module("Test");
        env.bind("Cell", 1, NameKind::Handle { arity: 2 })
            .expect("bind");
        assert_eq!(env.arity_of("Cell", 1), Some(2));
    }
}

#[cfg(test)]
mod seeding_shape_tests {
    use super::*;

    #[test]
    fn a_two_constructor_declaration_is_a_sum_not_a_record() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        // The SHAPE is what this task pins. WHICH module `Bool` lands in is the
        // attribution defect Task 5 fixes (measured: it is module 1,
        // `primitives`, because registration ran before `begin_named_module`).
        let kind = env
            .declarations_of("Bool")
            .map(|b| &b.kind)
            .next()
            .expect("Bool is declared");
        assert!(
            matches!(kind, NameKind::Sum { .. }),
            "`data Bool = False | True` has two constructors, so it is a Sum; got {kind:?}"
        );
    }

    #[test]
    fn a_constructor_binding_carries_only_itself() {
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        // A constructor has its OWN space (§1.4 `conid`), so it is asked for
        // there. Measured on GHC 9.10.3: `data P = P` beside `P = 5` is an
        // error, not a shadow, so `Con` is not `Var`.
        let binding = env
            .symbols
            .values()
            .find_map(|syms| syms.declared.get(&("False".to_string(), NameSpace::Con)))
            .expect("`False` is bound in the CONSTRUCTOR space");
        // A constructor NAMES ITS OWNER since the shape moved to the type: its
        // binding carries no shape of its own, so "carries only itself" is
        // stated by the binding kind.
        let (of, index) = match &binding.kind {
            NameKind::Constructor { of, index } => (of.clone(), *index),
            other => panic!("expected a constructor binding, got {other:?}"),
        };
        assert_eq!(of, "Bool", "`False` belongs to `Bool`");
        assert_eq!(index, 0, "`False` is the first constructor");
    }
}

#[cfg(test)]
mod module_symbols_tests {
    use super::*;

    #[test]
    fn each_module_keeps_its_own_declarations() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let a = env.begin_named_module("A");
        env.bind("X", a, NameKind::Handle { arity: 0 })
            .expect("A.X");
        let b = env.begin_named_module("B");
        env.bind("X", b, NameKind::Handle { arity: 1 })
            .expect("B.X");
        assert!(
            env.declared_in(a, "X", NameSpace::TyCon).is_some(),
            "module A declares X and must keep its own entry"
        );
        assert!(env.declared_in(b, "X", NameSpace::TyCon).is_some());
        assert_eq!(
            env.declared_in(a, "X", NameSpace::TyCon).map(|x| x.module),
            Some(a),
            "A's entry must belong to A, not to the last module that bound X"
        );
    }
}

#[cfg(test)]
mod ownership_resolution_tests {
    use super::*;

    #[test]
    fn one_entity_behind_two_routes_is_one_answer() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let d = env.begin_named_module("D");
        env.bind("d", d, NameKind::Handle { arity: 0 })
            .expect("D.d");
        let m = env.begin_named_module("M");
        env.add_import(m, d);
        assert!(
            matches!(
                env.resolve("d", NameSpace::TyCon, m),
                Resolution::Declared(_)
            ),
            "Haskell 2010 §5.5.2: the same entity by two routes is ONE entity"
        );
    }

    #[test]
    fn two_distinct_entities_are_ambiguous() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let b = env.begin_named_module("B");
        env.bind("x", b, NameKind::Handle { arity: 0 })
            .expect("B.x");
        let c = env.begin_named_module("C");
        env.bind("x", c, NameKind::Handle { arity: 0 })
            .expect("C.x");
        let a = env.begin_named_module("A");
        env.add_import(a, b);
        env.add_import(a, c);
        assert!(
            matches!(
                env.resolve("x", NameSpace::TyCon, a),
                Resolution::Ambiguous(_)
            ),
            "two distinct entities are ambiguous at the use"
        );
    }

    #[test]
    fn a_module_declaring_a_capability_name_makes_its_use_ambiguous() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let c = env
            .modules
            .iter()
            .find(|(_, m)| m.name == COMPILER_MODULE)
            .map(|(id, _)| *id)
            .expect("the Compiler module exists");
        let m = env.begin_module_with_imports("M", &[c]);
        env.bind(
            "Tuple2",
            m,
            NameKind::Sum {
                data: DataInfo::Data(vec![]),
                arity: 2,
            },
        )
        .expect("M.Tuple2");
        // A seeded name is another module's DECLARATION, not a privileged tier:
        // a local declaration of the same name leaves TWO reachable entities,
        // which §5.5.2 makes ambiguous at every USE. The DECLARATION itself
        // stays legal (GHC: `data Tuple2 = MyPair Double` compiles while the
        // name is never mentioned; mentioning it reports `Ambiguous`).
        match env.resolve("Tuple2", NameSpace::TyCon, m) {
            Resolution::Ambiguous(routes) => assert_eq!(
                routes.len(),
                2,
                "M's own `Tuple2` and the Compiler one are two distinct entities"
            ),
            Resolution::Declared(b) => panic!(
                "the seeded declaration is an ordinary import: a USE must be \
                 ambiguous, but this resolved to module {}",
                b.module
            ),
            Resolution::Unknown => panic!("`Tuple2` must be reachable"),
        }
    }

    #[test]
    fn two_declarations_of_one_name_in_one_module_is_an_error() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        env.begin_named_module("T");
        env.bind("Y", 1, NameKind::Handle { arity: 0 })
            .expect("the first declaration is fine");
        assert!(
            env.bind("Y", 1, NameKind::Handle { arity: 0 }).is_err(),
            "§4.4.1: one declaration list declares a name once"
        );
    }
}

#[cfg(test)]
mod recursive_compile_tests {
    use super::*;

    #[test]
    fn compiling_a_module_registers_its_dependencies_first() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        // The recursion already ran during seeding; ask it directly for the
        // prelude and check the attribution and the route.
        let prelude_id = env
            .modules
            .iter()
            .find(|(_, m)| m.name == "Prelude")
            .map(|(id, _)| *id)
            .expect("the prelude compiled");
        // `Ratio` is `RLC.Classes`'s own declaration (`data Ratio a = ...`);
        // the Prelude re-exports the class layer, it does not re-declare it.
        let class_layer = env
            .modules
            .iter()
            .find(|(_, m)| m.name == "RLC.Classes")
            .map(|(id, _)| *id)
            .expect("the class layer compiled");
        let ratio = env
            .declared_in(class_layer, "Ratio", NameSpace::TyCon)
            .expect("Ratio is RLC.Classes's own declaration");
        assert_eq!(
            ratio.module, class_layer,
            "a module's own declarations belong to it, not to whichever module registered last"
        );
        assert!(
            !env.modules[&prelude_id].imports.is_empty(),
            "the prelude must import its dependencies"
        );
        // There is no `primitives` module any more: `Integer` is a SHAPE in
        // `Compiler` (its payloads are the unlifted primitives, which no source
        // text can spell), so the prelude reaches it through `Compiler` alone.
        let compiler = env
            .modules
            .iter()
            .find(|(_, m)| m.name == COMPILER_MODULE)
            .map(|(id, _)| *id)
            .expect("Compiler exists");
        assert!(
            env.modules[&prelude_id].imports.contains(&compiler),
            "the prelude reaches the compiler's vocabulary through an import route"
        );
        assert!(
            env.declared_in(compiler, "Integer", NameSpace::TyCon)
                .is_some(),
            "`Integer` is the compiler's own declaration"
        );
    }

    #[test]
    fn a_module_body_reads_its_own_tables() {
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
        // A module's imports come from the CALLER, never from a self-scan: this
        // user module imports the compiler's prelude the way
        // `infer_module` does for a real program.
        let prelude = env
            .modules
            .iter()
            .find(|(_, m)| m.name == "Prelude")
            .map(|(id, _)| *id)
            .expect("the prelude compiled");
        let main = env.begin_module_with_imports("Main", &[prelude]);
        assert!(
            env.data_of("Maybe", main).is_some(),
            "a capability is visible everywhere"
        );
        assert!(
            env.data_of("Bool", main).is_some(),
            "the prelude is visible through the import route"
        );
    }
}
