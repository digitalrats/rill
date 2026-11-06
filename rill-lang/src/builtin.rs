//! Built-in factory contracts: whole-buffer built-ins callable from rill-lang.
//!
//! ONE built-in form exists: a whole-buffer `rill_core::Algorithm` that also
//! accepts NAMED parameter writes (`rill_core::traits::ParameterWrite`). A
//! foreign call returns exactly one value, so a multi-channel form has no
//! representation to dispatch to.
//!
//! A built-in is addressed by the parameter NAMES its catalog declaration
//! carries ([`crate::types::ffi::foreign_param_names`]), not by positional
//! slots: positional `set_param(index)` used to exist and required every factory to keep
//! its own index→setter agreement, which drifted silently (measured: `biquad`
//! read its cutoff as a filter type; `onepole` declared a `q` that reached
//! nothing). A name cannot drift from itself, so the control surface is names.
//!
//! Concrete bindings live outside this crate (e.g. `rill-adrift`); the language
//! owns the contract. Built-in SIGNATURES come from the FFI catalog (`foreign`
//! declarations in `TypeEnv::foreign_sigs`); the
//! [`ForeignRegistry`](crate::ffi::ForeignRegistry) holds only the Rust
//! FACTORIES that build runtime instances.

/// The runtime form of a built-in: a whole-buffer algorithm that also takes
/// named parameter writes.
///
/// A trait OBJECT can name only one non-auto trait, so the conjunction has to
/// exist as a trait rather than as `dyn Algorithm<T> + ParameterWrite`. It adds
/// NO methods and is implemented for every pair by the blanket impl below, so
/// no wrapper declares it: implementing `Algorithm<T>` and `ParameterWrite` is
/// all a built-in does.
pub trait Builtin<T: rill_core::math::Transcendental>:
    rill_core::traits::Algorithm<T> + rill_core::traits::ParameterWrite
{
}

impl<T: rill_core::math::Transcendental, A> Builtin<T> for A where
    A: rill_core::traits::Algorithm<T> + rill_core::traits::ParameterWrite
{
}

/// Whether a built-in is per-sample or whole-buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinKind {
    /// Whole-buffer `Algorithm` (1→1).
    Block,
}

/// How a registered built-in factory builds its runtime instance.
///
/// Mirrors the factory variants of
/// [`ForeignRegistry`](crate::ffi::ForeignRegistry). Runtime variant selection
/// follows the factory kind rather than the signal arity: a `Block` factory can
/// serve a multi-channel arity through the interpreter's interleaved path, so a
/// name must not be forced into the multichannel variant merely because it has
/// more than one input or output channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinFactoryKind {
    /// A whole-buffer single-channel factory.
    Block,
}
