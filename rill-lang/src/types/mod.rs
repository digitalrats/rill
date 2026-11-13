//! HM type system: scalar unification + arity synthesis.

pub mod boundary;
pub mod compiler;
pub mod ffi;
pub mod infer;
pub mod module;
pub mod registry;
pub mod symbol;
pub mod tcx;
pub mod ty;
pub mod unify;

pub use ffi::{ffi_sig_from_typeexpr, FfiSig, FfiSlot};
pub use symbol::Symbol;
pub use tcx::TyCtxt;
pub use ty::{ArrowTy, Block, Kind, Scheme, Subst, TypeVarId, ValueTy};
