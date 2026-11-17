//! The BOUNDARY representation of a type: what crosses a compilation unit.
//!
//! A [`Symbol`](crate::types::symbol::Symbol) is an index into ONE
//! [`Interner`](crate::types::symbol::Interner). Today that table belongs to
//! the whole compilation, which is why two units cannot be compiled
//! independently: a type minted in one unit is a bare number that only the
//! other unit's copy of the SAME table can read.
//!
//! Independence does not require agreeing on numbers. Composition of
//! `f : a -> a` with `g : a' -> b'` needs only the evidence that `a === a'`,
//! and that evidence can be carried as a NAME rather than a digit. So the
//! boundary carries [`BoundTy`]:
//!
//! * every `Symbol` is replaced by its SPELLING;
//! * every shape (application, arrow) is kept as structure;
//! * type VARIABLES keep their id, because a variable is bound by the
//!   definition being typed — it never needs to be looked up in a table.
//!
//! [`export_ty`] walks a local type into a `BoundTy`, and [`import_ty`] walks a
//! `BoundTy` back into a local type by resolving each spelling in the
//! RECEIVER's table. The receiver therefore never learns the sender's
//! numbering, and the sender's table may be dropped before the receiver runs.
//!
//! Measured: two units whose tables assign different numbers to the same name
//! (`Pair` = `#0` in one, `#3` in the other) unify correctly after
//! export/import, while the same two types compared WITHOUT the round trip fail
//! with `cannot unify value`.

use super::symbol::{Interner, Symbol};
use super::ty::{TypeVarId, ValueTy};

/// A type as it crosses a compilation-unit boundary.
///
/// It carries no [`Symbol`], so it is meaningful without the table that
/// produced it. Compare it structurally; resolution to a local [`ValueTy`]
/// happens in the receiving unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundTy {
    /// A leaf scalar that needs no table (`Int`, `Double`, `String`, `()`).
    ///
    /// These are language leaves, not declarations: `Int` is `ValueTy::Int`
    /// and never a `Con`, so there is nothing to spell.
    Leaf(Leaf),
    /// A named type applied to arguments — `Pair Double Double`, `List a`.
    ///
    /// The name is the SPELLING, which the receiver resolves in its own table.
    Named {
        /// The declared name, as written.
        name: String,
        /// The type arguments, in declaration order.
        args: Vec<BoundTy>,
    },
    /// An unboxed primitive, by spelling (`Int#`, `Double#`).
    Prim {
        /// The primitive's name, as written.
        name: String,
    },
    /// A dictionary argument, by the class spelling it stands for.
    Dict {
        /// The class name, as written.
        name: String,
    },
    /// An arrow `a -> r`, one argument per node (Haskell 2010 §4.3.3).
    Arrow(Box<BoundTy>, Box<BoundTy>),
    /// A type VARIABLE.
    ///
    /// The id is kept as-is: a variable is bound WITHIN the definition being
    /// typed, so both sides of any comparison agree on it without consulting
    /// any table. Two different declarations may both use `Var(3)` for
    /// unrelated variables and never meet.
    Var(TypeVarId),
    /// A type-constructor VARIABLE (a kind variable), kept for the same reason.
    TyConVar(TypeVarId),
    /// A type-constructor variable applied to arguments.
    TyConApp(TypeVarId, Vec<BoundTy>),
}

/// A leaf type that has no name in any table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leaf {
    /// `String`.
    ///
    /// `()` used to be here too, spelled as a leaf. It is `data Unit = ()` — a
    /// DECLARED type with a constructor — so it crosses a boundary as
    /// `Named { name: "Unit", args: [] }` like every other constructor
    /// application, and `Leaf` keeps only what has no name in any table.
    String,
}

impl BoundTy {
    /// A short structural rendering for diagnostics and test messages.
    ///
    /// Deliberately table-free: a boundary type must be printable by a unit
    /// that never saw the sender's table.
    pub fn render(&self) -> String {
        match self {
            BoundTy::Leaf(Leaf::String) => "String".into(),
            BoundTy::Named { name, args } => {
                if args.is_empty() {
                    name.clone()
                } else {
                    let inner: Vec<String> = args.iter().map(|a| a.render()).collect();
                    format!("{name} {}", inner.join(" "))
                }
            }
            BoundTy::Prim { name } => name.clone(),
            BoundTy::Dict { name } => format!("dict {name}"),
            BoundTy::Arrow(a, r) => format!("({} -> {})", a.render(), r.render()),
            BoundTy::Var(v) | BoundTy::TyConVar(v) => format!("v{v}"),
            BoundTy::TyConApp(v, args) => {
                let inner: Vec<String> = args.iter().map(|a| a.render()).collect();
                format!("k{v} {}", inner.join(" "))
            }
        }
    }
}

/// Replace every table index in `ty` with its spelling, in `names`.
///
/// After this call the result no longer depends on `names`, so the unit that
/// minted `ty` may be dropped.
pub fn export_ty(ty: &ValueTy, names: &Interner) -> BoundTy {
    match ty {
        // `Int` and `Double` have no leaf spelling to export: each is an
        // ordinary constructor application (`data Int = I# Int#`), so it takes
        // the `Named` path with every other data type. `Leaf` keeps only the
        // variants `ValueTy` still has — a leaf here would be a second boundary
        // spelling of a type that now has one.
        ValueTy::String => BoundTy::Leaf(Leaf::String),
        ValueTy::Con(sym, args) => BoundTy::Named {
            name: names.name_of(*sym),
            args: args.iter().map(|a| export_ty(a, names)).collect(),
        },
        ValueTy::Prim(sym) => BoundTy::Prim {
            name: names.name_of(*sym),
        },
        ValueTy::Dict(sym) => BoundTy::Dict {
            name: names.name_of(*sym),
        },
        ValueTy::Thunk(a, r) => {
            BoundTy::Arrow(Box::new(export_ty(a, names)), Box::new(export_ty(r, names)))
        }
        ValueTy::Var(v) => BoundTy::Var(*v),
        ValueTy::TyConVar(v) => BoundTy::TyConVar(*v),
        ValueTy::TyConApp(v, args) => {
            BoundTy::TyConApp(*v, args.iter().map(|a| export_ty(a, names)).collect())
        }
    }
}

/// Rebuild a local type from a boundary type, in the RECEIVER's table.
///
/// Each spelling is interned here, so the result uses the receiver's own
/// numbering and has no relationship to the sender's. This is where the
/// receiving unit "resolves a name it imported".
pub fn import_ty(ty: &BoundTy, names: &Interner) -> ValueTy {
    match ty {
        BoundTy::Leaf(Leaf::String) => ValueTy::String,
        BoundTy::Named { name, args } => ValueTy::Con(
            names.intern(name),
            args.iter().map(|a| import_ty(a, names)).collect(),
        ),
        // A primitive is minted as a CONSTRUCTOR, matching how `ValueTy::Prim`
        // is produced elsewhere from a spelling (see `TypeEnv::prim_of_name`).
        BoundTy::Prim { name } => ValueTy::Prim(names.intern(name)),
        BoundTy::Dict { name } => ValueTy::Dict(names.intern(name)),
        BoundTy::Arrow(a, r) => {
            ValueTy::Thunk(Box::new(import_ty(a, names)), Box::new(import_ty(r, names)))
        }
        BoundTy::Var(v) => ValueTy::Var(*v),
        BoundTy::TyConVar(v) => ValueTy::TyConVar(*v),
        BoundTy::TyConApp(v, args) => {
            ValueTy::TyConApp(*v, args.iter().map(|a| import_ty(a, names)).collect())
        }
    }
}

/// The symbol a boundary name resolves to in this table.
///
/// A one-name shorthand for [`import_ty`]'s core operation, for callers that
/// have a name rather than a whole type.
pub fn symbol_of_name(name: &str, names: &Interner) -> Symbol {
    names.intern(name)
}

#[cfg(test)]
mod tests;
