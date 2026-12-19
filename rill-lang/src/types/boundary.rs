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
//! (`Tuple2` = `#0` in one, `#3` in the other) unify correctly after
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
    /// A named type applied to arguments — `Tuple2 Double Double`, `List a`.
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
    /// The BOTTOM type: an expression with no value (GHC's `forall a. a`).
    ///
    /// It crosses the boundary as itself, not as a variable: `Var` means "not
    /// resolved yet", which a receiver must keep unifying, while `Bottom` is a
    /// settled answer that unifies with anything and never binds. Sending one
    /// as the other would make a receiver treat a never-returns expression as
    /// an unknown type.
    Bottom,
    /// A nested `forall` polytype: bound variables (ids and source names),
    /// its class constraints, and the body.
    Forall {
        /// Bound variables, in dependency order.
        vars: Vec<(TypeVarId, String)>,
        /// Class constraints over the bound or outer variables.
        constraints: Vec<(String, TypeVarId)>,
        /// The body.
        body: Box<BoundTy>,
    },
    /// An unboxed 1-tuple `(# a #)`.
    UnboxedTuple1(Box<BoundTy>),
    /// An unboxed 2-tuple `(# a, b #)`.
    UnboxedTuple2(Box<BoundTy>, Box<BoundTy>),
    /// An unboxed 3-tuple `(# a, b, c #)`.
    UnboxedTuple3(Box<BoundTy>, Box<BoundTy>, Box<BoundTy>),
}

impl BoundTy {
    /// A short structural rendering for diagnostics and test messages.
    ///
    /// Deliberately table-free: a boundary type must be printable by a unit
    /// that never saw the sender's table.
    pub fn render(&self) -> String {
        match self {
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
            // GHC spells it `forall a. a`; the short form names the same fact.
            BoundTy::Bottom => "forall a. a".to_string(),
            BoundTy::TyConApp(v, args) => {
                let inner: Vec<String> = args.iter().map(|a| a.render()).collect();
                format!("k{v} {}", inner.join(" "))
            }
            BoundTy::UnboxedTuple1(a) => format!("(# {} #)", a.render()),
            BoundTy::UnboxedTuple2(a, b) => format!("(# {}, {} #)", a.render(), b.render()),
            BoundTy::UnboxedTuple3(a, b, c) => {
                format!("(# {}, {}, {} #)", a.render(), b.render(), c.render())
            }
            BoundTy::Forall {
                vars,
                constraints,
                body,
            } => {
                let names: Vec<String> = vars.iter().map(|(_, n)| n.clone()).collect();
                let cs = if constraints.is_empty() {
                    String::new()
                } else {
                    let list: Vec<String> = constraints
                        .iter()
                        .map(|(c, v)| format!("{c} v{v}"))
                        .collect();
                    format!("{} => ", list.join(", "))
                };
                format!("forall {}. {cs}{}", names.join(" "), body.render())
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
        // EVERY type is a constructor application now (`data Int = I# Int#`,
        // `type String = [Char]`), so all of them take the `Named` path and a
        // boundary type never needs a table-free leaf spelling.
        ValueTy::Con(sym, _, args) => BoundTy::Named {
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
        ValueTy::Bottom => BoundTy::Bottom,
        ValueTy::TyConVar(v) => BoundTy::TyConVar(*v),
        ValueTy::TyConApp(v, args) => {
            BoundTy::TyConApp(*v, args.iter().map(|a| export_ty(a, names)).collect())
        }
        ValueTy::Forall(p) => BoundTy::Forall {
            vars: p.vars.clone(),
            constraints: p.constraints.clone(),
            body: Box::new(export_ty(&p.body, names)),
        },
        ValueTy::UnboxedTuple1(a) => BoundTy::UnboxedTuple1(Box::new(export_ty(a, names))),
        ValueTy::UnboxedTuple2(a, b) => {
            BoundTy::UnboxedTuple2(Box::new(export_ty(a, names)), Box::new(export_ty(b, names)))
        }
        ValueTy::UnboxedTuple3(a, b, c) => BoundTy::UnboxedTuple3(
            Box::new(export_ty(a, names)),
            Box::new(export_ty(b, names)),
            Box::new(export_ty(c, names)),
        ),
    }
}

/// Rebuild a local type from a boundary type, in the RECEIVER's table.
///
/// Each spelling is interned here, so the result uses the receiver's own
/// numbering and has no relationship to the sender's. This is where the
/// receiving unit "resolves a name it imported".
pub fn import_ty(ty: &BoundTy, names: &Interner) -> ValueTy {
    match ty {
        BoundTy::Named { name, args } => ValueTy::Con(
            names.intern(name),
            crate::types::ty::ModuleId::default(),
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
        BoundTy::Bottom => ValueTy::Bottom,
        BoundTy::TyConVar(v) => ValueTy::TyConVar(*v),
        BoundTy::TyConApp(v, args) => {
            ValueTy::TyConApp(*v, args.iter().map(|a| import_ty(a, names)).collect())
        }
        BoundTy::Forall {
            vars,
            constraints,
            body,
        } => ValueTy::Forall(Box::new(crate::types::ty::PolyTy {
            vars: vars.clone(),
            constraints: constraints.clone(),
            body: import_ty(body, names),
        })),
        BoundTy::UnboxedTuple1(a) => ValueTy::UnboxedTuple1(Box::new(import_ty(a, names))),
        BoundTy::UnboxedTuple2(a, b) => {
            ValueTy::UnboxedTuple2(Box::new(import_ty(a, names)), Box::new(import_ty(b, names)))
        }
        BoundTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(import_ty(a, names)),
            Box::new(import_ty(b, names)),
            Box::new(import_ty(c, names)),
        ),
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
