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
use rill_core::traits::{Algorithm, ParamValue};

/// What a builtin entry may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capabilities {
    /// Operates on its arguments and the read-only parameter snapshot only.
    Pure,
    /// May use the declared capability context (memory, I/O, state, params).
    Env,
}

/// A host call's evaluated argument.
pub enum HostArg<T: Transcendental> {
    /// A scalar argument (`Double`/`Int` converted to `f64`).
    Scalar(f64),
    /// A signal-buffer argument; the handle is borrowed from the world page pool.
    Buffer(rill_core::memory::RegionHandle<T>),
    /// An opaque Rust-owned resource carried across host boundaries.
    Opaque(std::sync::Arc<dyn std::any::Any + Send + Sync>),
}

/// A host call's result value.
pub enum HostResult<T: Transcendental> {
    /// A scalar result (`Double`).
    Scalar(f64),
    /// A signal-buffer result allocated from the capability page pool.
    Buffer(rill_core::memory::RegionHandle<T>),
    /// A first-class block algorithm value; applying it to a buffer runs it.
    Builtin(Box<dyn Builtin<T>>),
    /// An opaque Rust-owned resource, freed when the value is dropped.
    Opaque(std::sync::Arc<dyn std::any::Any + Send + Sync>),
}

/// The IO capability view passed to an `Env` host entry.
pub struct WorldIo<'a> {
    /// Lines written to standard output.
    pub stdout: &'a mut Vec<String>,
    /// Lines written to standard error.
    pub stderr: &'a mut Vec<String>,
}

/// The explicit capability context of one host/builtin invocation.
pub struct HostCall<'a, T: Transcendental> {
    /// Evaluated arguments in application order.
    pub args: &'a [HostArg<T>],
    /// Read-only parameter snapshot (sample rate + named parameters).
    pub params: &'a rill_core::Params,
    /// Page-pool capability, present only for `Env` entries.
    pub memory: Option<&'a mut PagePool<T>>,
    /// IO/console capability, present only for `Env` entries.
    pub io: Option<&'a mut WorldIo<'a>>,
    /// The entry's capability class.
    pub capabilities: Capabilities,
}

type HostFn<T> = Box<
    dyn for<'a> Fn(HostCall<'a, T>) -> Result<HostResult<T>, crate::ir::Fault>
        + Send
        + Sync
        + 'static,
>;

type BlockFactory<T> = std::sync::Arc<
    dyn Fn(&[f64], f32, Option<&mut PagePool<T>>) -> Box<dyn Builtin<T>> + Send + Sync,
>;
/// Dynamic arity sentinel: the lowered declaration supplies the arity (used by
/// compatibility block registrations whose scalar count depends on the call).
pub(crate) const HOST_DYNAMIC_ARITY: usize = usize::MAX;
enum Factory<T: Transcendental> {
    Host {
        arity: usize,
        capabilities: Capabilities,
        f: HostFn<T>,
        factory: Option<BlockFactory<T>>,
    },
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

    /// Register a host function with an explicit arity and capability class.
    pub fn register_fn_with_capabilities(
        &mut self,
        symbol: impl Into<String>,
        arity: usize,
        capabilities: Capabilities,
        f: impl for<'a> Fn(HostCall<'a, T>) -> Result<HostResult<T>, crate::ir::Fault>
            + Send
            + Sync
            + 'static,
    ) {
        self.entries.insert(
            symbol.into(),
            Factory::Host {
                arity,
                capabilities,
                f: Box::new(f),
                factory: None,
            },
        );
    }

    /// Register a pure host function.
    pub fn register_fn(
        &mut self,
        symbol: impl Into<String>,
        arity: usize,
        f: impl for<'a> Fn(HostCall<'a, T>) -> Result<HostResult<T>, crate::ir::Fault>
            + Send
            + Sync
            + 'static,
    ) {
        self.register_fn_with_capabilities(symbol, arity, Capabilities::Pure, f);
    }

    /// Register a host constructor (a host entry whose result may be a
    /// first-class `Builtin` value applied by ordinary application).
    pub fn register_ctor(
        &mut self,
        symbol: impl Into<String>,
        arity: usize,
        f: impl for<'a> Fn(HostCall<'a, T>) -> Result<HostResult<T>, crate::ir::Fault>
            + Send
            + Sync
            + 'static,
    ) {
        self.register_fn_with_capabilities(symbol, arity, Capabilities::Env, f);
    }

    /// Register a whole-buffer filter `Block` factory through the host API.
    ///
    /// Compatibility entry: the closure builds the algorithm with the scalar
    /// arguments, applies the named parameter writes, and returns it as a
    /// first-class `HostResult::Builtin` (or processes a directly supplied
    /// buffer when the declaration has no scalar prefix).
    pub fn register_block(
        &mut self,
        name: impl Into<String>,
        factory: impl Fn(&[f64], f32, Option<&mut PagePool<T>>) -> Box<dyn Builtin<T>>
            + Send
            + Sync
            + 'static,
    ) {
        let symbol = name.into();
        let factory: BlockFactory<T> = std::sync::Arc::new(factory);
        let f_factory = std::sync::Arc::clone(&factory);
        let f_symbol = symbol.clone();
        self.entries.insert(
            symbol,
            Factory::Host {
                arity: HOST_DYNAMIC_ARITY,
                capabilities: Capabilities::Env,
                f: Box::new(move |call| {
                    let mut params = Vec::new();
                    let mut input = None;
                    for a in call.args {
                        match a {
                            HostArg::Scalar(v) => params.push(*v),
                            HostArg::Buffer(h) => input = Some(h.clone()),
                            HostArg::Opaque(_) => {
                                return Err(crate::ir::Fault::User {
                                    message: format!(
                                        "`{f_symbol}` does not accept an opaque argument"
                                    ),
                                })
                            }
                        }
                    }
                    let sr = call.params.sample_rate;
                    let mut memory = call.memory;
                    let mut algo = f_factory(&params, sr, memory.as_deref_mut());
                    Algorithm::init(algo.as_mut(), sr);
                    let names = crate::types::ffi::foreign_param_names(&f_symbol);
                    for (i, v) in params.iter().enumerate() {
                        if let Some(name) = names.get(i) {
                            let _ = algo.write_parameter(name, ParamValue::Float(*v as f32));
                        }
                    }
                    if let Some(input) = input {
                        let out = memory.and_then(|pool| pool.take()).ok_or(
                            crate::ir::Fault::Exhausted {
                                what: "buffer page pool exhausted",
                            },
                        )?;
                        input.with_data(|i| {
                            out.with_data_mut(|o| {
                                let n = i.len().min(o.len());
                                let _ =
                                    Algorithm::process(algo.as_mut(), Some(&i[..n]), &mut o[..n]);
                            });
                        });
                        return Ok(HostResult::Buffer(out));
                    }
                    Ok(HostResult::Builtin(algo))
                }),
                factory: Some(factory),
            },
        );
    }

    /// Register a whole-buffer generator factory: scalar arguments build and
    /// configure the algorithm, then `process(None, …)` fills a fresh buffer.
    pub(crate) fn register_block_generator(
        &mut self,
        name: impl Into<String>,
        arity: usize,
        factory: impl Fn(&[f64], f32, Option<&mut PagePool<T>>) -> Box<dyn Builtin<T>>
            + Send
            + Sync
            + 'static,
    ) {
        let symbol = name.into();
        let factory: BlockFactory<T> = std::sync::Arc::new(factory);
        let f_factory = std::sync::Arc::clone(&factory);
        let f_symbol = symbol.clone();
        self.entries.insert(
            symbol,
            Factory::Host {
                arity,
                capabilities: Capabilities::Env,
                f: Box::new(move |call| {
                    let mut params = Vec::new();
                    for a in call.args {
                        match a {
                            HostArg::Scalar(v) => params.push(*v),
                            _ => {
                                return Err(crate::ir::Fault::User {
                                    message: format!("`{f_symbol}` expects scalar arguments"),
                                })
                            }
                        }
                    }
                    let sr = call.params.sample_rate;
                    let mut memory = call.memory;
                    let mut algo = f_factory(&params, sr, memory.as_deref_mut());
                    Algorithm::init(algo.as_mut(), sr);
                    let names = crate::types::ffi::foreign_param_names(&f_symbol);
                    for (i, v) in params.iter().enumerate() {
                        if let Some(name) = names.get(i) {
                            let _ = algo.write_parameter(name, ParamValue::Float(*v as f32));
                        }
                    }
                    let out =
                        memory
                            .and_then(|pool| pool.take())
                            .ok_or(crate::ir::Fault::Exhausted {
                                what: "buffer page pool exhausted",
                            })?;
                    out.with_data_mut(|o| {
                        let _ = Algorithm::process(algo.as_mut(), None, o);
                    });
                    Ok(HostResult::Buffer(out))
                }),
                factory: Some(factory),
            },
        );
    }

    /// Whether `symbol` names a host entry (function/ctor/legacy block).
    pub(crate) fn is_host_entry(&self, symbol: &str) -> bool {
        self.entries.contains_key(symbol)
    }

    /// The explicit arity of a host entry; `None` for dynamic-arity entries
    /// (whose arity comes from the lowered declaration).
    pub(crate) fn host_arity(&self, symbol: &str) -> Option<usize> {
        match self.entries.get(symbol) {
            Some(Factory::Host { arity, .. }) if *arity != HOST_DYNAMIC_ARITY => Some(*arity),
            _ => None,
        }
    }

    /// The capability class of a host entry.
    pub(crate) fn host_capabilities(&self, symbol: &str) -> Option<Capabilities> {
        match self.entries.get(symbol) {
            Some(Factory::Host { capabilities, .. }) => Some(*capabilities),
            None => None,
        }
    }

    /// Invoke a host entry with its capability context.
    pub(crate) fn invoke_host(
        &self,
        symbol: &str,
        call: HostCall<'_, T>,
    ) -> Option<Result<HostResult<T>, crate::ir::Fault>> {
        match self.entries.get(symbol) {
            Some(Factory::Host { f, .. }) => Some(f(call)),
            None => None,
        }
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
            Factory::Host {
                factory: Some(f), ..
            } => Some(f(params, sample_rate, allocator)),
            _ => None,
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
            Factory::Host { .. } => BuiltinFactoryKind::Block,
        })
    }
}
