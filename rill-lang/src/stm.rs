//! Software transactional memory: `TVar`, `STM`, and the transaction log.
//!
//! # The shape, and why it is this shape
//!
//! GHC's signatures are
//!
//! ```haskell
//! atomically :: STM a -> IO a
//! data TVar a                       -- no phantom `s` anywhere
//! retry      :: STM a
//! orElse     :: STM a -> STM a -> STM a
//! ```
//!
//! The absence of a phantom region parameter is deliberate and measured: a
//! `TVar` is shared between threads BY DESIGN, so there is no region to isolate
//! it to. What keeps STM safe is that `readTVar`/`writeTVar` exist only inside
//! `STM`, and `atomically` is the only door out.
//!
//! `retry` is the interesting one. GHC makes it the primitive `retry#`, which
//! never returns to its continuation, so `retry >> m` never runs `m` (measured
//! on 9.10.3 for three spellings). An interpreter has no such primitive; here
//! `retry` raises a flag that the block walker checks at the end of the
//! instruction that produced it, which is exactly "the continuation is not run".
//!
//! # The log
//!
//! `writeTVar` does NOT touch the `TVar`: it appends to the transaction's log.
//! Commit is the only mutation, so a retried attempt leaves nothing behind
//! (measured on GHC: a write followed by `retry` inside `orElse` leaves the
//! `TVar` untouched).
//!
//! # Versioning
//!
//! Every `TVar` carries a version bumped on commit. A transaction records the
//! version it READ; if any of those versions moved before commit, the transaction
//! re-runs. That is optimistic concurrency, and it is what makes two threads
//! writing the same `TVar` correct without locks around the body.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::shared_value::SharedValue;

/// A transactional variable: an identity plus the current pure value.
///
/// The value is a [`SharedValue`] and not a `Value` because a `TVar` is shared
/// between threads and `Value` is not `Send` (it holds arena refs and `Rc`s).
/// `readTVar` rebuilds it in the reading thread's arena; `writeTVar` projects it
/// back.
#[derive(Debug)]
pub struct TVar {
    /// The committed value, or `None` before the first commit.
    value: Mutex<Option<Arc<SharedValue>>>,
    /// Bumped on every commit, so a reader can tell its snapshot is stale.
    version: AtomicU64,
}

/// A handle to a `TVar` in the shared store.
///
/// The index names an entry in [`StmStore::vars`]; handles are what a program
/// holds (as `Value::Opaque`), never the `TVar` itself.
pub type TVarId = u32;

/// The shared store every thread's `atomically` talks to.
///
/// One store is shared by every thread that participates in a program's STM
/// traffic. It is `Send + Sync` because it holds only `Mutex`es and
/// `SharedValue`s.
#[derive(Debug, Default)]
pub struct StmStore {
    /// The variables, indexed by [`TVarId`].
    vars: Mutex<Vec<Arc<TVar>>>,
    /// Wakes every waiting transaction after a commit.
    changed: Condvar,
}

impl TVar {
    /// A fresh variable holding `init`.
    pub fn new(init: Option<SharedValue>) -> Self {
        Self {
            value: Mutex::new(init.map(Arc::new)),
            version: AtomicU64::new(0),
        }
    }

    /// The current value and its version, read under ONE lock.
    ///
    /// The value and the version must be a CONSISTENT pair. Reading them under
    /// two locks lets a commit slip between, so an attempt records a version that
    /// does not describe the value it saw — measured: one lost increment in four
    /// threads × 100, because that attempt validated as fresh.
    pub fn read(&self) -> (Option<Arc<SharedValue>>, u64) {
        let guard = self.value.lock().unwrap_or_else(|e| e.into_inner());
        let v = guard.clone();
        let ver = self.version.load(Ordering::Acquire);
        drop(guard);
        (v, ver)
    }

    /// The current version only (no value copy).
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Commit `value`: store it and bump the version, under one lock so a
    /// concurrent [`Self::read`] cannot observe a mismatched pair.
    pub fn commit(&self, value: Arc<SharedValue>) {
        let mut guard = self.value.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(value);
        self.version.fetch_add(1, Ordering::AcqRel);
        drop(guard);
    }
}

/// One write made by a transaction attempt.
#[derive(Debug, Clone)]
struct Write {
    /// Which variable.
    var: TVarId,
    /// The value to commit.
    value: Arc<SharedValue>,
}

/// A transaction attempt's log.
///
/// Writes are deferred to commit, so `retry` discards them by dropping the log —
/// that is what makes a retried attempt leave no trace.
#[derive(Debug, Default)]
pub struct TxLog {
    /// Variables read, with the version seen.
    reads: HashMap<TVarId, u64>,
    /// Writes, in application order (last wins at commit).
    writes: Vec<Write>,
}

impl TxLog {
    /// Record a read of `var` at `version`.
    pub fn note_read(&mut self, var: TVarId, version: u64) {
        self.reads.insert(var, version);
    }

    /// Record a write. Nothing is stored yet.
    pub fn write(&mut self, var: TVarId, value: Arc<SharedValue>) {
        self.writes.push(Write { var, value });
    }

    /// How many writes are logged — a mark for [`Self::truncate_writes`].
    pub fn write_mark(&self) -> usize {
        self.writes.len()
    }

    /// Discard writes logged after `mark`, keeping the reads.
    ///
    /// This is `orElse`'s rollback: when the first branch retries, the writes IT
    /// made must not survive into the second branch, but the variables it READ
    /// must still be validated — a transaction that waits on a variable has to
    /// remember it is waiting on it.
    pub fn truncate_writes(&mut self, mark: usize) {
        self.writes.truncate(mark);
    }

    /// The value this attempt has pending for `var`, if any.
    ///
    /// A transaction must see its OWN writes: `writeTVar t 42 >> readTVar t` is
    /// 42 in GHC, because the log shadows the store for the duration of the
    /// attempt. Reading only the store would answer with the pre-write value.
    pub fn pending(&self, var: TVarId) -> Option<&Arc<SharedValue>> {
        // Last write wins, so scan backwards.
        self.writes
            .iter()
            .rev()
            .find(|w| w.var == var)
            .map(|w| &w.value)
    }

    /// Whether any variable this attempt read has moved since.
    pub fn is_stale(&self, store: &StmStore) -> bool {
        store.any_changed(&self.reads)
    }

    /// Validate and apply, atomically with respect to every other committer.
    ///
    /// `false` means a variable this attempt READ moved since, so nothing was
    /// written and the caller must run the body again.
    ///
    /// Validation and mutation happen under ONE store-wide lock. Splitting them
    /// loses updates: measured 249 instead of 400 for four threads × 100
    /// increments, because two attempts could both validate, then both commit
    /// from the same stale snapshot.
    pub fn try_commit(self, store: &StmStore) -> bool {
        store.commit_if_fresh(&self.reads, &self.writes)
    }
}

impl StmStore {
    /// A store with no variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a variable and return its handle.
    pub fn new_var(&self, init: Option<SharedValue>) -> TVarId {
        let mut vars = self.vars.lock().unwrap_or_else(|e| e.into_inner());
        vars.push(Arc::new(TVar::new(init)));
        (vars.len() - 1) as TVarId
    }

    /// The variable behind `id`, if it exists.
    pub fn get(&self, id: TVarId) -> Option<Arc<TVar>> {
        let vars = self.vars.lock().unwrap_or_else(|e| e.into_inner());
        vars.get(id as usize).cloned()
    }

    /// How many variables the store holds.
    pub fn len(&self) -> usize {
        self.vars.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Whether the store is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether any variable in `seen` has a different version now.
    fn any_changed(&self, seen: &HashMap<TVarId, u64>) -> bool {
        // Re-check under the same lock the store uses for lookups, so a commit
        // cannot interleave between the read and the comparison in a way that
        // hides a change.
        let vars = self.vars.lock().unwrap_or_else(|e| e.into_inner());
        seen.iter().any(|(id, v)| {
            vars.get(*id as usize)
                .map(|tv| tv.version() != *v)
                .unwrap_or(true)
        })
    }

    /// Validate `seen` and, only if nothing moved, apply `writes`.
    ///
    /// The whole check-and-apply runs under the store lock, which is what makes
    /// the optimistic protocol correct: no commit can slip between validation
    /// and mutation.
    fn commit_if_fresh(&self, seen: &HashMap<TVarId, u64>, writes: &[Write]) -> bool {
        let vars = self.vars.lock().unwrap_or_else(|e| e.into_inner());
        let stale = seen.iter().any(|(id, v)| {
            vars.get(*id as usize)
                .map(|tv| tv.version() != *v)
                .unwrap_or(true)
        });
        if stale {
            return false;
        }
        for w in writes {
            if let Some(tv) = vars.get(w.var as usize) {
                tv.commit(w.value.clone());
            }
        }
        self.changed.notify_all();
        true
    }

    /// Wake every transaction blocked on this store.
    pub fn notify_all(&self) {
        let _guard = self.vars.lock().unwrap_or_else(|e| e.into_inner());
        self.changed.notify_all();
    }

    /// Block until the store changes, or until `timeout`.
    ///
    /// A `retry` with no read set would wait forever (GHC reports "blocked
    /// indefinitely"); the caller's attempt bound turns that into a loud error,
    /// so this only ever waits when something could actually wake it.
    pub fn wait_for_change(&self) {
        let guard = self.vars.lock().unwrap_or_else(|e| e.into_inner());
        let _unused = self
            .changed
            .wait_timeout(guard, std::time::Duration::from_millis(50));
    }
}
