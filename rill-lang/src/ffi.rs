//! FFI factory registry: name → Rust implementation factory for foreign
//! builtins declared in the language (`foreign name : TypeExpr;`).
//!
//! The language owns the signature; this registry owns the implementation. A
//! foreign call's `Instr::CallBlock` is resolved against
//! [`WorldState::ffi`](crate::program::WorldState) when the world is seated for
//! an IR (see [`WorldState::seat`](crate::program::WorldState::seat)).
//!
//! The runtime dispatches by [`crate::program::BuiltinInst`] variant: a `Block`
//! builtin runs through `Algorithm::process`, a multichannel builtin through
//! the multi-channel algorithm trait's `process`. Variant selection is by
//! factory kind, not signal arity — a `Block` factory is a whole-buffer block
//! builtin that may serve multi-channel signal arity via the interpreter's
//! interleaved path, so it stays a [`Builtin`] regardless of arity and is
//! never wrapped into a multichannel adapter.

use std::collections::HashMap;

use crate::builtin::{Builtin, BuiltinFactoryKind};
use rill_core::math::Transcendental;
use rill_core::memory::PagePool;

type BlockFactory<T> =
    Box<dyn Fn(&[f64], f32, Option<&mut PagePool<T>>) -> Box<dyn Builtin<T>> + Send + Sync>;
enum Factory<T: Transcendental> {
    Block(BlockFactory<T>),
}

/// A registry of Rust implementations for foreign-declared builtins.
pub struct ForeignRegistry<T: Transcendental> {
    entries: HashMap<String, Factory<T>>,
}

impl<T: Transcendental> Default for ForeignRegistry<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Transcendental> ForeignRegistry<T> {
    /// An empty registry.
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    /// Register a whole-buffer `Block` factory.
    pub fn register_block(
        &mut self,
        name: impl Into<String>,
        factory: impl Fn(&[f64], f32, Option<&mut PagePool<T>>) -> Box<dyn Builtin<T>>
            + Send
            + Sync
            + 'static,
    ) {
        self.entries
            .insert(name.into(), Factory::Block(Box::new(factory)));
    }

    /// Build a whole-buffer `Block` factory instance for `name`, if registered.
    pub(crate) fn build_block(
        &self,
        name: &str,
        params: &[f64],
        sample_rate: f32,
        allocator: Option<&mut PagePool<T>>,
    ) -> Option<Box<dyn Builtin<T>>> {
        match self.entries.get(name)? {
            Factory::Block(f) => Some(f(params, sample_rate, allocator)),
        }
    }

    /// Build `name` in its DEFAULT state at the given sample rate.
    ///
    /// This is the contract a built-in's NAME carries: a factory must produce a
    /// working instance with no parameters applied, and every control then
    /// arrives through [`ParameterWrite::write_parameter`]. A factory that
    /// needed values at construction would make its name depend on hidden state
    /// — the defect class that positional `set_param` allowed to drift.
    pub fn instantiate(&self, name: &str, sample_rate: f32) -> Option<Box<dyn Builtin<T>>> {
        self.build_block(name, &[], sample_rate, None)
    }

    /// The factory kind registered for `name`, if any.
    pub(crate) fn kind(&self, name: &str) -> Option<BuiltinFactoryKind> {
        self.entries.get(name).map(|f| match f {
            Factory::Block(_) => BuiltinFactoryKind::Block,
        })
    }
}
