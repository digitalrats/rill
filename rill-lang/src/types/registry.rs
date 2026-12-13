//! The module REGISTRY: the active subsystem that resolves, creates and caches
//! modules.
//!
//! A module is identified by its name, and asking for it twice must return the
//! same module. That is a cache, and caching is not a table lookup: resolving a
//! module may require resolving its DEPENDENCIES first, which may require
//! reading a file, which may fail. So the registry is a subsystem with a
//! policy, not a `const` list:
//!
//! * it asks each module for ITS OWN dependencies, instead of handing it every
//!   module that happened to be listed earlier (`IMPLICIT_IMPORTS[..upto]`).
//!   Positional dependencies made the order of the list carry meaning, and a
//!   module could not say what it actually needed;
//! * it caches by name, so a diamond (`A` and `B` both import `Compiler`)
//!   produces ONE module, not two;
//! * a module whose content is assembled in Rust (`Source::Builtin`) and one
//!   read from a file (`Source::File`) go through the same path, which is what
//!   makes user modules a matter of adding a `Source`, not a second code path;
//! * a cycle is an error, not a stack overflow.
//!
//! The graph is a DAG: a module declares its dependencies, and they are created
//! before it.

use std::collections::HashMap;

use crate::error::{CompileError, Span};
use crate::mode::Mode;
use crate::types::ty::{Import, ModuleId, ModuleInfo, Source, TypeEnv};

/// What the registry knows about one module before it is created.
#[derive(Debug, Clone)]
pub struct ModuleDef {
    /// The import request that names this module.
    pub import: Import,
    /// The modules it DEPENDS on, by name.
    ///
    /// Declared, never inferred from a list's order: `prelude` depends on
    /// `Compiler` and `primitives` because it says so, not because they happen
    /// to be listed above it.
    pub dependencies: Vec<String>,
}

/// The active module subsystem.
#[derive(Debug, Default)]
pub struct ModuleRegistry {
    /// Every module the registry can create, by name.
    defs: HashMap<String, ModuleDef>,
    /// Names whose creation is in progress, so a cycle is reported instead of
    /// recursing forever.
    in_progress: Vec<String>,
    /// The cache: name → the id it was created with.
    built: HashMap<String, ModuleId>,
}

impl ModuleRegistry {
    /// An empty registry.
    pub fn new() -> ModuleRegistry {
        ModuleRegistry::default()
    }

    /// Register a module definition.
    ///
    /// Registering a name twice replaces the earlier definition, which is what
    /// makes a user module able to shadow a compiler-supplied one of the same
    /// name: the registry resolves by NAME, and the last definition wins.
    pub fn define(&mut self, def: ModuleDef) {
        self.defs.insert(def.import.name.clone(), def);
    }

    /// Whether the registry knows a module by this name.
    pub fn knows(&self, name: &str) -> bool {
        self.defs.contains_key(name)
    }

    /// The id a module was created with, if it has been created.
    pub fn built(&self, name: &str) -> Option<ModuleId> {
        self.built.get(name).copied()
    }

    /// Resolve, create and cache the module `name`.
    ///
    /// Dependencies are created first, in the order the module declares them.
    /// The result is cached, so asking twice is one creation and one lookup.
    ///
    /// `create` is the caller's construction step: the registry owns the ORDER
    /// and the CACHE, while the environment owns how a module's declarations
    /// are assembled. That split is what lets a `Builtin` module and a parsed
    /// one share this path.
    pub fn resolve(
        &mut self,
        name: &str,
        mode: Mode,
        env: &mut TypeEnv,
        create: &mut dyn FnMut(
            &mut TypeEnv,
            &ModuleDef,
            &[ModuleId],
            Mode,
        ) -> Result<ModuleId, CompileError>,
    ) -> Result<ModuleId, CompileError> {
        // THE CACHE.
        if let Some(id) = self.built.get(name) {
            return Ok(*id);
        }
        // A CYCLE: the module is already being created further up the stack.
        if self.in_progress.iter().any(|n| n == name) {
            return Err(CompileError::Type {
                msg: format!("module `{name}` imports itself"),
                span: Span::new(0, 0),
            });
        }
        let Some(def) = self.defs.get(name).cloned() else {
            return Err(CompileError::Type {
                msg: format!("unknown module `{name}`"),
                span: Span::new(0, 0),
            });
        };
        // A module the current mode does not import is not created through this
        // request: `lazy-prelude` is an ordinary module that a Strict program
        // simply does not ask for.
        if !def.import.applies_to(mode) {
            return Err(CompileError::Type {
                msg: format!("module `{name}` is not available in this mode"),
                span: Span::new(0, 0),
            });
        }

        self.in_progress.push(name.to_string());
        let mut dep_ids: Vec<ModuleId> = Vec::with_capacity(def.dependencies.len());
        for dep in def.dependencies.clone() {
            let id = self.resolve(&dep, mode, env, create)?;
            if !dep_ids.contains(&id) {
                dep_ids.push(id);
            }
        }
        let id = create(env, &def, &dep_ids, mode)?;
        self.in_progress.pop();
        self.built.insert(name.to_string(), id);
        Ok(id)
    }
}

/// The dependencies a compiler-supplied module declares.
///
/// They are stated, not positional: `Compiler` is first because nothing
/// precedes it, and every later module depends on it explicitly.
pub fn builtin_dependencies(name: &str) -> Vec<String> {
    match name {
        // The primitive tokens. `Integer` lives here, and its bodies name
        // primitive types only.
        // The UNLIFTED types are the bottom: they declare nothing.
        "RLC.prim" => Vec::new(),
        // The lifted types and the operations over them: `data Int = I# Int#`
        // names `Unlifted`'s `Int#`.
        "RLC.base" => vec!["RLC.prim".to_string()],
        // The `ST` family threads `State#`, which the primitives declare — the
        // same edge GHC has from `GHC.Internal.ST` to `GHC.Prim`.
        "RLC.Internal.ST" => vec!["RLC.base".to_string()],
        // The prelude names `Integer` (from `primitives`) and the seeded
        // classes; it depends on both.
        // The Prelude does NOT import `Data.Ix`: measured on GHC 9.10.3,
        // `rangeSize` with no import is `Variable not in scope`, and only
        // `import Data.Ix` brings the class in. The Prelude re-exports nothing
        // of it, so a program that enumerates or offsets an index imports that
        // module — chapter 14's own arrangement.
        // The Prelude's `runST`, `STRef` operations and the `Monad (ST s)`
        // instances all name the family, so the façade depends on it — exactly
        // as `Control.Monad.ST` sits above `GHC.Internal.ST` in GHC.
        // THE CLASS LAYER names `Bool`, `Int`, `Double`, `[]` and the tuple
        // constructors — all `RLC.base` — and NOTHING above it, which is what
        // makes it the layer's floor. GHC splits the same content across
        // `GHC.Classes`, `GHC.Internal.Base`, `.Show`, `.Num` and `.Enum`;
        // one module here is enough because no consumer imports them
        // separately.
        "RLC.Classes" => vec!["RLC.base".to_string()],
        "Prelude" => vec![
            "RLC.base".to_string(),
            "RLC.Internal.ST".to_string(),
            // The Prelude IMPORTS the class layer and re-exports it (§5.2 form
            // 2), exactly as GHC's Prelude re-exports `GHC.Internal.Base`.
            "RLC.Classes".to_string(),
            // And the public half of `Foldable`, which its source imports.
            "Data.Foldable".to_string(),
        ],
        // `Foldable`'s methods name `Monoid`, `mappend`, `mempty`, `Eq`, `Ord`,
        // `Num`, `max`, `min` — all declared by `RLC.Classes`, which sits
        // BELOW. That is the edge that removes the cycle: `Foldable` no longer
        // needs anything the Prelude declares.
        "Data.Foldable" => vec!["RLC.base".to_string(), "RLC.Classes".to_string()],
        // The FFI catalog names prelude types.
        // The storage library: its signatures name `Array`, `Tuple2`, `Int`,
        // which `RLC.base` declares.
        "Data.Array" => vec!["RLC.base".to_string(), "Data.Ix".to_string()],
        // The index instances name `listRange` (`RLC.base`) and the tuple
        // constructors (`RLC.base`'s seeded shapes).
        "Data.Ix" => vec!["RLC.base".to_string()],
        // The Arrow vocabulary names `Tuple2` and `Monad`, both of which the
        // Prelude declares.
        "Control.Arrow" => vec!["RLC.base".to_string(), "Prelude".to_string()],
        // `Rill` is the signal library's surface: the `foreign fn` catalog and,
        // through `Rill.Classes`, the `Buffer` class. It re-exports that module
        // the way a library module re-exports its own class layer.
        "Rill" => vec![
            "RLC.base".to_string(),
            "Prelude".to_string(),
            "Rill.Classes".to_string(),
        ],
        // The BUFFER class layer. `Buffer` is a class over a TYPE CONSTRUCTOR
        // and its instances name `FixedBuffer`/`Tape`, which `RLC.base`
        // declares; nothing above it is needed, which keeps the layer acyclic.
        "Rill.Classes" => vec!["RLC.base".to_string()],
        _ => Vec::new(),
    }
}

/// A `ModuleInfo` for a module about to be created.
///
/// Kept next to the registry because the two must agree on what a module's
/// identity is: its name and its imports.
pub fn module_info(name: &str, imports: Vec<ModuleId>) -> ModuleInfo {
    ModuleInfo {
        name: name.to_string(),
        import_specs: std::collections::HashMap::new(),
        imports,
        exports: None,
        export_members: Vec::new(),
        bodies: Vec::new(),
        value_tys: std::collections::HashMap::new(),
        literal_tys: std::collections::HashMap::new(),
        values: std::collections::HashMap::new(),
        reduced: std::collections::HashMap::new(),
    }
}

/// Whether a source can be created by the registry at all.
pub fn source_is_supported(source: &Source) -> bool {
    matches!(
        source,
        Source::Embedded(_) | Source::Builtin | Source::File(_)
    )
}
