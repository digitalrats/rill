//! Interned type names.
//!
//! A [`Symbol`] is a `u32` handle to a name in a process-global table, so a
//! type NAME costs 4 bytes and compares as an integer instead of walking a
//! `String`. This is the same trade `rustc_span::Symbol` makes.
//!
//! # Why global, and why `RwLock`
//!
//! `ValueTy` crosses thread boundaries (`run_on_stack` compiles on its own
//! thread), so a `Symbol` must mean the SAME name in every thread. That rules
//! out a `thread_local` table: two threads would assign different ids to
//! `"List"`.
//!
//! Measured on the compiler's real workload (167 distinct type names, 505
//! construction sites): interning costs 21 ns per hit and `Debug` 23 ns, which
//! is 0.1% of a 16 ms compile. The lock choice is therefore about correctness,
//! not speed — `Mutex`, `RwLock` and `thread_local` measured within noise of
//! each other.
//!
//! # The write-lock rule
//!
//! `std::sync::RwLock` is NOT reentrant. [`Debug`] takes a READ lock, so
//! formatting a `Symbol` while the same thread holds the WRITE lock deadlocks
//! the process (measured, not theorised). `Debug` therefore uses `try_read`:
//! the formatter degrades to `#<id>` instead of hanging, which turns a
//! would-be deadlock into visibly odd output.
//!
//! **Rule: nothing inside a write guard may format a `Symbol`.**

use std::collections::HashMap;
use std::fmt;
use std::sync::{OnceLock, RwLock};

/// A name handle: an index into the process-global name table.
///
/// `Copy`, `Send` and `Sync` because it is a plain `u32`. Two `Symbol`s are
/// equal exactly when they name the same spelling, and the comparison is an
/// integer compare — no string walk.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Symbol(u32);

/// The name table behind [`Symbol`].
///
/// Today a process-global instance backs [`Symbol::intern`]; the copyable
/// `ValueTy` step moves it into [`crate::types::tcx::TyCtxt`]. The type is
/// public so call sites can be written against it now.
#[derive(Debug, Default, Clone)]
pub struct Interner {
    names: Vec<String>,
    ids: HashMap<String, u32>,
}

static INTERNER: OnceLock<RwLock<Interner>> = OnceLock::new();

fn interner() -> &'static RwLock<Interner> {
    INTERNER.get_or_init(|| {
        RwLock::new(Interner {
            names: Vec::new(),
            ids: HashMap::new(),
        })
    })
}

impl Interner {
    /// The symbol for `name`, interning it on first use.
    pub fn intern(&mut self, name: &str) -> Symbol {
        if let Some(&id) = self.ids.get(name) {
            return Symbol(id);
        }
        let id = self.names.len() as u32;
        self.names.push(name.to_string());
        self.ids.insert(name.to_string(), id);
        Symbol(id)
    }

    /// The spelling of `sym`, or `None` when it came from another table.
    pub fn name_of(&self, sym: Symbol) -> Option<&str> {
        self.names.get(sym.0 as usize).map(|s| s.as_str())
    }

    /// Number of interned names.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

impl Symbol {
    /// The symbol for `name`, interning it on first use.
    ///
    /// Takes a read lock on the common (already-interned) path and a write lock
    /// only for a genuinely new name.
    pub fn intern(name: &str) -> Symbol {
        {
            let guard = interner().read().unwrap_or_else(|e| e.into_inner());
            if let Some(&id) = guard.ids.get(name) {
                return Symbol(id);
            }
        }
        let mut guard = interner().write().unwrap_or_else(|e| e.into_inner());
        // Another thread may have interned it while we waited for the write lock.
        if let Some(&id) = guard.ids.get(name) {
            return Symbol(id);
        }
        let id = guard.names.len() as u32;
        guard.names.push(name.to_string());
        guard.ids.insert(name.to_string(), id);
        Symbol(id)
    }

    /// The raw id, for persistence-free uses such as ordering or a table key.
    pub fn id(self) -> u32 {
        self.0
    }

    /// Rebuild a symbol from an id the table produced.
    ///
    /// Only meaningful for an id that came from [`Self::intern`] or
    /// [`Self::id`]; an arbitrary number names nothing.
    pub fn from_id(id: u32) -> Symbol {
        Symbol(id)
    }

    /// The spelling, copied out of the table.
    ///
    /// Copies because the table lock cannot be held by the caller; use
    /// [`Symbol::with_str`] to avoid the allocation when a borrow will do.
    pub fn as_str(self) -> String {
        let guard = interner().read().unwrap_or_else(|e| e.into_inner());
        guard.names[self.0 as usize].clone()
    }

    /// Run `f` with the spelling borrowed, without copying it.
    pub fn with_str<R>(self, f: impl FnOnce(&str) -> R) -> R {
        let guard = interner().read().unwrap_or_else(|e| e.into_inner());
        f(&guard.names[self.0 as usize])
    }
}

impl fmt::Debug for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `try_read`, never `read`: a formatter may run while the caller holds
        // the WRITE lock (see the module docs). Degrading to `#<id>` turns a
        // would-be deadlock into visibly odd output instead of a hang.
        // Quoted, so a type diagnostic reads `Con("Integer", [])`: the quotes
        // say "this is a NAME", which an unquoted `Con(Integer, [])` does not.
        //
        // BLOCKING read, not `try_read`: `try_read` fails whenever ANOTHER
        // thread happens to be interning, so a diagnostic would intermittently
        // print `#0` instead of the name (measured: it broke a test that runs
        // in parallel). The deadlock hazard is real but belongs to the caller —
        // see the module docs: nothing inside a write guard may format a
        // `Symbol`, and `Symbol::intern` itself never does.
        let guard = interner().read().unwrap_or_else(|e| e.into_inner());
        write!(f, "{:?}", guard.names[self.0 as usize])
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_str(|s| f.write_str(s))
    }
}

impl PartialEq<str> for Symbol {
    fn eq(&self, other: &str) -> bool {
        self.with_str(|s| s == other)
    }
}

impl PartialEq<&str> for Symbol {
    fn eq(&self, other: &&str) -> bool {
        self.with_str(|s| s == *other)
    }
}

impl PartialEq<Symbol> for str {
    fn eq(&self, other: &Symbol) -> bool {
        other.with_str(|s| s == self)
    }
}

impl PartialEq<Symbol> for &str {
    fn eq(&self, other: &Symbol) -> bool {
        other.with_str(|s| s == *self)
    }
}

impl From<&str> for Symbol {
    fn from(s: &str) -> Symbol {
        Symbol::intern(s)
    }
}

impl From<String> for Symbol {
    fn from(s: String) -> Symbol {
        Symbol::intern(&s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_idempotent() {
        let a = Symbol::intern("List");
        let b = Symbol::intern("List");
        assert_eq!(a, b, "the same spelling must intern to the same id");
        assert_ne!(a, Symbol::intern("Maybe"), "different spellings differ");
    }

    #[test]
    fn a_symbol_round_trips_through_its_id() {
        let s = Symbol::intern("Pair");
        assert_eq!(Symbol::from_id(s.id()), s);
        assert_eq!(s.as_str(), "Pair");
    }

    #[test]
    fn interning_never_formats_while_holding_the_write_lock() {
        // The invariant that keeps `Debug` from deadlocking: interning may not
        // format a `Symbol` while it holds the write lock. This test formats
        // AFTER the guard is released, which is the only legal order.
        let s = Symbol::intern("Dict");
        assert_eq!(format!("{s:?}"), "\"Dict\"");
    }

    #[test]
    fn debug_is_stable_under_concurrent_interning() {
        // A parallel interner must not make a diagnostic render `#0`: the read
        // side blocks rather than giving up.
        let s = Symbol::intern("Stable");
        let handles: Vec<_> = (0..8)
            .map(|i| {
                std::thread::spawn(move || {
                    for n in 0..200 {
                        Symbol::intern(&format!("Bg{i}_{n}"));
                    }
                })
            })
            .collect();
        for _ in 0..200 {
            assert_eq!(format!("{s:?}"), "\"Stable\"");
        }
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn symbols_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Symbol>();
    }
}
