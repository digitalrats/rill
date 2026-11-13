//! The `Module` trait: what every module is, regardless of where it comes from.
//!
//! A module has a name, declares its dependencies, and contributes DECLARATIONS.
//! Everything else about it — how those declarations are obtained — is the
//! implementation's business:
//!
//! * [`TextModule`] parses the text the compiler carries (`PRIMITIVES`,
//!   `PRELUDE`, `LAZY_PRELUDE`, the FFI catalog);
//! * [`BuiltinModule`] assembles them in Rust (the `Compiler` module, which owns
//!   every seeded name: `Pair`, `Maybe`, `runST`, the opaque handles);
//! * [`FileModule`] reads a file and parses it (a user module).
//!
//! The point of the trait is that the REGISTRY never asks which kind it is. It
//! calls `dependencies()` and `declares()`, and the module answers. Adding a
//! fourth kind — a module fetched from a package, say — adds an implementation
//! and changes nothing else.
//!
//! ## Why the accessors are "own"
//!
//! [`Module::own_declaration`], [`Module::own_shape`] and [`Module::own_arity`]
//! answer "what does THIS module declare", never "what is visible FROM here".
//! Visibility is a property of the import GRAPH, not of one module: two modules
//! can both be reachable from a third, and whether a name is ambiguous depends
//! on that whole chain. So the graph query stays on the environment
//! (`TypeEnv`), which owns the links, while each module answers only for itself.

use crate::ast::Decl;
use crate::error::CompileError;
use crate::mode::Mode;
use crate::types::ty::{DataInfo, NameBinding};

/// One module: a name, its dependencies, and its declarations.
pub trait Module {
    /// The module's name, as an `import` spells it and as a diagnostic reports
    /// it.
    fn name(&self) -> &str;

    /// The modules this one DEPENDS on, by name.
    ///
    /// Declared, never inferred from a list's position: `prelude` depends on
    /// `Compiler` and `primitives` because it says so.
    fn dependencies(&self) -> Vec<String>;

    /// The declarations this module contributes.
    ///
    /// This is the ONE operation that differs between implementations, and the
    /// reason the trait exists.
    fn declares(&self) -> Result<Vec<Decl>, CompileError>;

    /// Whether the module's text may spell `Int#`-style primitives.
    ///
    /// Derived from the OWNER, never stated: compiler-carried text may, user
    /// text may not (Haskell 2010 §2.2 makes `#` a symbol, so `Int#` is not an
    /// identifier there).
    fn allows_hash_names(&self) -> bool;

    /// The names this import TAKES — GHC's `import M (x, y)` — or `None` for
    /// "everything the module declares".
    fn exports(&self) -> Option<&[&str]>;

    /// Whether this module is imported by a program running `mode`.
    ///
    /// A property of the IMPORT — "is this `import` line written here?" — not of
    /// the module. `lazy-prelude` is an ordinary module that a Strict program
    /// simply does not import.
    fn applies_to(&self, mode: Mode) -> bool;

    /// What THIS module declares under `name`, if anything.
    ///
    /// Not "what is visible from here": that needs the import chain, which the
    /// environment owns.
    fn own_declaration(&self, name: &str) -> Option<&NameBinding>;

    /// The DATA shape THIS module declares for `name`.
    fn own_shape(&self, name: &str) -> Option<&DataInfo>;

    /// The type-constructor arity THIS module declares for `name`.
    fn own_arity(&self, name: &str) -> Option<usize>;
}

/// A module whose declarations come from text the compiler carries.
#[derive(Debug, Clone)]
pub struct TextModule {
    /// Module name.
    pub name: String,
    /// Source text.
    pub source: &'static str,
    /// Declared dependencies.
    pub dependencies: Vec<String>,
    /// Names the import takes, or `None` for all.
    pub exports: Option<Vec<String>>,
    /// The mode this import applies to, if it is conditional.
    pub only_in: Option<Mode>,
}

impl Module for TextModule {
    fn name(&self) -> &str {
        &self.name
    }

    fn dependencies(&self) -> Vec<String> {
        self.dependencies.clone()
    }

    fn declares(&self) -> Result<Vec<Decl>, CompileError> {
        // Tokenize with hash names allowed: the text belongs to the compiler, so
        // it may spell `Int#`.
        let tokens = crate::lexer::tokenize_with(self.source, true)?;
        let program = crate::parser::parse(&tokens, self.source.as_bytes())?;
        Ok(bound_by_exports(program.decls, self.exports.as_deref()))
    }

    fn allows_hash_names(&self) -> bool {
        true
    }

    fn exports(&self) -> Option<&[&str]> {
        None
    }

    fn applies_to(&self, mode: Mode) -> bool {
        self.only_in.is_none_or(|required| required == mode)
    }

    fn own_declaration(&self, _name: &str) -> Option<&NameBinding> {
        // A text module's declarations are produced by `declares()` and
        // registered by the caller; the module itself does not store a table.
        None
    }

    fn own_shape(&self, _name: &str) -> Option<&DataInfo> {
        None
    }

    fn own_arity(&self, _name: &str) -> Option<usize> {
        None
    }
}

/// A module whose declarations are assembled in Rust.
///
/// The `Compiler` module is the only one today: it owns every seeded name
/// (`Pair`, `Maybe`, `Set`, `runST`, the opaque handles). It is an ordinary
/// module in every other respect — a name, an id, its own symbol table, and
/// other modules import it — which is why the registry treats it like any other
/// entry.
#[derive(Debug, Clone, Default)]
pub struct BuiltinModule {
    /// Module name.
    pub name: String,
    /// Declared dependencies.
    pub dependencies: Vec<String>,
    /// The declarations, assembled in Rust.
    pub decls: Vec<Decl>,
}

impl Module for BuiltinModule {
    fn name(&self) -> &str {
        &self.name
    }

    fn dependencies(&self) -> Vec<String> {
        self.dependencies.clone()
    }

    fn declares(&self) -> Result<Vec<Decl>, CompileError> {
        Ok(self.decls.clone())
    }

    fn allows_hash_names(&self) -> bool {
        // It is the compiler's own module: `Int#` is its vocabulary.
        true
    }

    fn exports(&self) -> Option<&[&str]> {
        None
    }

    fn applies_to(&self, _mode: Mode) -> bool {
        true
    }

    fn own_declaration(&self, _name: &str) -> Option<&NameBinding> {
        None
    }

    fn own_shape(&self, _name: &str) -> Option<&DataInfo> {
        None
    }

    fn own_arity(&self, _name: &str) -> Option<usize> {
        None
    }
}

/// A module read from a file.
///
/// Nothing in the compiler creates one yet: `Source::File` is what a user
/// `import` will use, and this implementation is the place that will read it.
#[derive(Debug, Clone)]
pub struct FileModule {
    /// Module name.
    pub name: String,
    /// The file to read.
    pub path: std::path::PathBuf,
    /// Declared dependencies.
    pub dependencies: Vec<String>,
}

impl Module for FileModule {
    fn name(&self) -> &str {
        &self.name
    }

    fn dependencies(&self) -> Vec<String> {
        self.dependencies.clone()
    }

    fn declares(&self) -> Result<Vec<Decl>, CompileError> {
        let source = std::fs::read_to_string(&self.path).map_err(|e| CompileError::Type {
            msg: format!("cannot read module `{}`: {e}", self.name),
            span: crate::error::Span::new(0, 0),
        })?;
        // A USER module: the text may not spell `Int#`.
        let tokens = crate::lexer::tokenize(&source)?;
        let program = crate::parser::parse(&tokens, source.as_bytes())?;
        Ok(program.decls)
    }

    fn allows_hash_names(&self) -> bool {
        false
    }

    fn exports(&self) -> Option<&[&str]> {
        None
    }

    fn applies_to(&self, _mode: Mode) -> bool {
        true
    }

    fn own_declaration(&self, _name: &str) -> Option<&NameBinding> {
        None
    }

    fn own_shape(&self, _name: &str) -> Option<&DataInfo> {
        None
    }

    fn own_arity(&self, _name: &str) -> Option<usize> {
        None
    }
}

/// Keep only the declarations named by an import list.
///
/// GHC's `import M (x, y)` introduces exactly those names. A module with no list
/// imports everything, so `None` keeps everything.
fn bound_by_exports(decls: Vec<Decl>, exports: Option<&[String]>) -> Vec<Decl> {
    let Some(allowed) = exports else {
        return decls;
    };
    decls
        .into_iter()
        .filter(|d| allowed.iter().any(|n| n == d.name()))
        .collect()
}
