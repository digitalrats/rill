//! Convenience re-exports.
//!
//! ```
//! use rill_lang::prelude::*;
//! ```

pub use crate::builtin::BuiltinKind;
pub use crate::compile;
pub use crate::error::{CompileError, Span};
pub use crate::program::{WorldConfig, WorldState};
pub use crate::program_runner::{run_on_stack, ProgramRunner};

// The runtime dictionary value's slot and kernel vocabulary (see
// a `DictDesc`).
pub use crate::arena::DictSlot;
// The dictionary table's compile-time description and the one kernel table.
pub use crate::ir::DictDesc;
