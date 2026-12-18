//! Execution backends: turn IR plus a seated [`WorldState`] into a running
//! program.
//!
//! [`WorldState`]: crate::program::WorldState

pub mod interp;
pub mod stg;
