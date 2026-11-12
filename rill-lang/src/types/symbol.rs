//! Interned type names.
//!
//! A [`Symbol`] is a `u32` handle into an [`Interner`]. Interning a name once
//! makes a type NAME cost 4 bytes and compare as an integer instead of walking
//! a `String`, and — the reason the handle is `Copy` — it makes copying a
//! `ValueTy` a register move rather than an allocation (measured: `ValueTy` is
//! 32 bytes with a `u32` handle).
//!
//! # The table belongs to a COMPILATION, never to the process
//!
//! This is an embeddable language: two programs may be compiled in one process,
//! concurrently, or many times in a long-lived server. A process-global table
//! would make a `Symbol` mean different names depending on what was compiled
//! earlier, and would never release anything.
//!
//! So the [`Interner`] is an ORDINARY VALUE: it lives in
//! [`TypeEnv`](crate::types::ty::TypeEnv) during compilation and travels with
//! the compiled [`Ir`](crate::ir::Ir) afterwards, because `Ir::decls[].ty`
//! holds `ValueTy`s whose `Symbol`s must stay resolvable. `Ir` and its table are
//! one artefact — a `Symbol` is never valid without the table that produced it.
//!
//! # Resolving a symbol
//!
//! [`Symbol::with_str`] and friends take the table explicitly:
//!
//! ```text
//!     sym.with_str(&env.names, |s| s == "Integer")
//! ```
//!
//! There is NO context-free resolver. A caller that genuinely has no table (a
//! free function comparing against a literal) must either take `&Interner` or
//! be made a method on the type that owns it. That is deliberate: a hidden
//! global lookup is exactly the state this type exists to avoid.
//!
//! # Why `Copy` is not negotiable
//!
//! `ValueTy` is copied throughout inference and lowering. With a `String` or
//! `Rc<str>` payload every one of those copies would allocate or refcount,
//! growing compile time and stack depth with the size of the program. The
//! `u32` handle keeps every copy free.

use std::collections::HashMap;
use std::fmt;

/// A name handle: an index into an [`Interner`].
///
/// `Copy`, `Send` and `Sync` because it is a plain `u32` — see the module docs
/// for why that is a hard requirement. A `Symbol` is only meaningful to the
/// table that produced it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Symbol(u32);

/// The name table behind [`Symbol`].
///
/// Owned by the compilation (and then by the [`Ir`](crate::ir::Ir) it
/// produced). `Clone` so a compiled artefact can carry its own copy; `Default`
/// for a fresh compilation.
#[derive(Debug, Default, Clone)]
pub struct Interner {
    /// Interior mutability so `intern` works through `&self`.
    ///
    /// Interning is a CACHE FILL, not a semantic mutation: asking for the symbol
    /// of a name twice yields the same answer, and nothing else about the table
    /// changes. Making it take `&mut self` forced every caller — including
    /// `Lowerer`, which holds `&TypeEnv` — to demand a mutable environment just
    /// to name a type it already knew. The state is still per-VALUE (one table
    /// per compilation, owned by `TypeEnv`), which is what keeps this out of
    /// global variables: two tables never see each other.
    ///
    /// `Arc<RwLock<_>>`, not `RefCell`, for two independent reasons:
    ///
    /// 1. **Sharing.** A clone of the table must be the SAME table, not an
    ///    equal one. `TypeEnv` is cloned to type the Prelude in its own
    ///    context (`infer_program_with`), and that context INTERNS names the
    ///    prelude declares. With a deep-copied table the two tables assign
    ///    different ids to the same name, so a `Symbol` minted in one context
    ///    spells nothing in the other — measured as
    ///    `cannot unify Con(#1, [Double]) with Con(#9, [Var(1)])` on
    ///    essentially every test. `Arc` makes every clone the same table, which
    ///    is what "one table per compilation" has to mean.
    /// 2. **Threads.** A compiled [`Ir`](crate::ir::Ir) carries this table, and
    ///    `Ir` must stay `Send + Sync` so several OS threads can run the same
    ///    program (measured: `tests/threads_share_only_stm.rs`). A `RefCell` is
    ///    neither.
    ///
    /// Reads dominate — a compile interns a few hundred names and then only
    /// resolves them — so the read-write split costs nothing.
    state: std::sync::Arc<std::sync::RwLock<InternerState>>,
}

#[derive(Debug, Default, Clone)]
struct InternerState {
    names: Vec<String>,
    ids: HashMap<String, u32>,
}

impl Interner {
    /// An empty table.
    pub fn new() -> Interner {
        Interner::default()
    }

    /// The symbol for `name`, interning it on first use.
    pub fn intern(&self, name: &str) -> Symbol {
        // A poisoned lock means another thread panicked while filling the
        // table. The table itself is only appended to, so what survives is
        // still consistent; recover it rather than propagating the panic into
        // an unrelated diagnostic.
        if let Some(&id) = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .ids
            .get(name)
        {
            return Symbol(id);
        }
        let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&id) = st.ids.get(name) {
            return Symbol(id);
        }
        let id = st.names.len() as u32;
        st.names.push(name.to_string());
        st.ids.insert(name.to_string(), id);
        Symbol(id)
    }

    /// The spelling of `sym`, COPIED out.
    ///
    /// A copy because the table is behind a `RefCell`: a borrow cannot outlive
    /// the call. Callers that only compare use [`Symbol::is`], which avoids the
    /// allocation. The id is only meaningful in THIS table, so an id past the
    /// end names nothing and renders as a placeholder rather than panicking — a
    /// diagnostic must never abort a compile.
    pub fn name_of(&self, sym: Symbol) -> String {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .names
            .get(sym.0 as usize)
            .cloned()
            .unwrap_or_else(|| "<unknown symbol>".to_string())
    }

    /// Whether `sym` spells `text` in THIS table.
    ///
    /// The table-only form of [`Symbol::is`], for a reader that holds an
    /// [`Interner`] and nothing else — a compiled [`Ir`](crate::ir::Ir), which
    /// outlives the type environment.
    pub fn sym_is(&self, sym: Symbol, text: &str) -> bool {
        self.name_of(sym) == text
    }

    /// Number of interned names.
    pub fn len(&self) -> usize {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .names
            .len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .names
            .is_empty()
    }
}

impl Symbol {
    /// The raw id, for a table key or an ordering.
    pub fn id(self) -> u32 {
        self.0
    }

    /// Rebuild a symbol from an id THIS table produced.
    ///
    /// Only meaningful for an id that came from [`Interner::intern`] or
    /// [`Symbol::id`]; an arbitrary number names nothing.
    pub fn from_id(id: u32) -> Symbol {
        Symbol(id)
    }

    /// The spelling, resolved through `env`'s table.
    pub fn as_str(self, env: &crate::types::ty::TypeEnv) -> String {
        env.names.name_of(self).to_string()
    }

    /// Run `f` with the spelling borrowed.
    pub fn with_str<R>(self, env: &crate::types::ty::TypeEnv, f: impl FnOnce(&str) -> R) -> R {
        // The table is behind a `RefCell`, so the borrow cannot be handed to
        // `f`. Resolving once copies the name, but it is ONE copy at a site
        // that needed a `&str` anyway.
        let name = env.names.name_of(self);
        f(&name)
    }

    /// Whether this symbol spells `text`.
    pub fn is(self, env: &crate::types::ty::TypeEnv, text: &str) -> bool {
        env.names.name_of(self) == text
    }
}

impl fmt::Debug for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // An id with no table is all this type can say on its own; a caller
        // that wants the NAME formats it through `Interner`. Diagnostics that
        // reach a user go through `TypeEnv::type_spelling`, which has the table.
        write!(f, "#{}", self.0)
    }
}
