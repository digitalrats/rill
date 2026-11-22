//! # Memory audit — who owns what, and who let it go
//!
//! The arena answers "how many slots are live" with [`Arena::live`]. That number
//! is true and nearly useless on its own: it says a program leaked, not WHAT it
//! leaked. Every investigation in this crate that started from `live()` had to
//! instrument the interpreter by hand to find out, because the arena kept the
//! total and discarded the partition.
//!
//! This module keeps the partition.
//!
//! [`Arena::live`]: super::Arena::live
//!
//! # Categories, not call sites
//!
//! A [`Category`] is the KIND of owner being charged, declared through
//! [`Arena::set_category`](super::Arena::set_category) — the same way
//! `set_region` declares the current owner for boundary release. A call site is
//! set around a unit of work and every `alloc` in between is charged to it, so
//! no `alloc` call site changes and no per-allocation argument is threaded
//! through the executor.
//!
//! # Cost
//!
//! Nothing here is atomic. The arena is single-threaded by construction
//! (`&mut self` is the only way in, and it moves between threads by ownership
//! transfer, never by sharing), so an atomic counter would pay for a guarantee
//! that does not apply.
//!
//! The partition is kept only under the `debug` feature
//! ([`enabled`](self::enabled)). A release build counts nothing beyond the
//! `live` total it already kept, so the RT path is untouched.
//!
//! # Invariants are not diagnostics
//!
//! One check does NOT live behind the feature: naming a slot that is no longer
//! occupied. That is a broken invariant, not a statistic, and it is the failure
//! this whole module exists to make legible — so it answers with the slot's last
//! known origin in every build.

use core::fmt;

/// What kind of owner a slot is charged to.
///
/// The set is closed and small on purpose: it names the distinct reasons this
/// crate allocates arena slots, so a leak report reads as "12 slots still held by
/// `Thunk`" rather than as a count. A category that is not on this list is
/// [`Category::Other`], which is itself a finding — an allocation nobody
/// categorized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum Category {
    /// A value produced by lowering an instruction: the ordinary case.
    #[default]
    Lowering,
    /// A slot owned by an open `ST`/`IO` boundary (released with the region).
    Region,
    /// The world's threaded token — the one value that outlives every region.
    WorldToken,
    /// A payload or handle for the signal side (buffers, pages).
    Buffer,
    /// A dictionary descriptor held for the world's lifetime.
    Dictionary,
    /// A thunk's memo cell, which stays live for the thunk's lifetime.
    Thunk,
    /// An allocation into the shared capture-cell store.
    Capture,
    /// An allocation no caller claimed. Seeing this in a report is the report.
    Other,
}

impl Category {
    /// Every category, in report order.
    pub const ALL: [Category; 8] = [
        Category::Lowering,
        Category::Region,
        Category::WorldToken,
        Category::Buffer,
        Category::Dictionary,
        Category::Thunk,
        Category::Capture,
        Category::Other,
    ];

    /// The index of this category in [`ALL`](Self::ALL).
    #[inline]
    pub fn index(self) -> usize {
        match self {
            Category::Lowering => 0,
            Category::Region => 1,
            Category::WorldToken => 2,
            Category::Buffer => 3,
            Category::Dictionary => 4,
            Category::Thunk => 5,
            Category::Capture => 6,
            Category::Other => 7,
        }
    }

    /// The name used in reports.
    pub fn name(self) -> &'static str {
        match self {
            Category::Lowering => "lowering",
            Category::Region => "region",
            Category::WorldToken => "world-token",
            Category::Buffer => "buffer",
            Category::Dictionary => "dictionary",
            Category::Thunk => "thunk",
            Category::Capture => "capture",
            Category::Other => "other",
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether the per-category partition is being kept.
///
/// `true` only with the `debug` feature. Callers that want to FAIL a test on a
/// leak should read this first: a zero count in a build that counts nothing is
/// not evidence of a clean run.
#[inline]
pub const fn enabled() -> bool {
    cfg!(feature = "debug")
}

/// One arena's partition: creations and releases per [`Category`].
///
/// This is a snapshot, not a live view: it is a plain `Copy` value a test or a
/// report can hold while the arena keeps running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ArenaStats {
    /// Slots created, per category.
    pub created: [u64; Category::ALL.len()],
    /// Slots released, per category.
    pub released: [u64; Category::ALL.len()],
    /// Slots created but not released, per category.
    pub live: [u64; Category::ALL.len()],
}

impl ArenaStats {
    /// The total created across every category.
    pub fn total_created(&self) -> u64 {
        self.created.iter().sum()
    }

    /// The total released across every category.
    pub fn total_released(&self) -> u64 {
        self.released.iter().sum()
    }

    /// The total still live across every category.
    pub fn total_live(&self) -> u64 {
        self.live.iter().sum()
    }

    /// Every category with a non-zero live count, in [`Category::ALL`] order.
    ///
    /// This is the one line an investigation wants: it turns "247 slots live"
    /// into "200 thunk, 40 region, 7 world-token".
    pub fn live_by_category(&self) -> impl Iterator<Item = (Category, u64)> + '_ {
        Category::ALL
            .into_iter()
            .map(|c| (c, self.live[c.index()]))
            .filter(|(_, n)| *n != 0)
    }

    /// A one-line report of the live partition, or `"empty"`.
    ///
    /// `arena 247 live: thunk 200, region 40, world-token 7`
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .live_by_category()
            .map(|(c, n)| format!("{c} {n}"))
            .collect();
        if parts.is_empty() {
            "arena empty".to_string()
        } else {
            format!("arena {} live: {}", self.total_live(), parts.join(", "))
        }
    }
}

/// Where a slot came from, kept for a dead slot's post-mortem.
///
/// Recorded at `alloc` only under the `debug` feature. It answers the question a
/// dangling-copy fault raises: this ref names nothing — what WAS it, and who
/// freed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Origin {
    /// The category that owned it.
    pub category: Category,
    /// Allocation sequence: 1 for the arena's first allocation, and so on.
    /// Comparing two origins orders them without wall-clock time.
    pub seq: u64,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.category, self.seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_indices_match_their_names() {
        // A report indexes `created[cat.index()]`, so an index that disagrees
        // with `ALL` would label one category's count as another's.
        for (i, c) in Category::ALL.iter().enumerate() {
            assert_eq!(c.index(), i, "{c} is out of place in ALL");
        }
    }

    #[test]
    fn a_summary_names_only_the_live_categories() {
        let mut s = ArenaStats::default();
        s.created[Category::Thunk.index()] = 200;
        s.released[Category::Thunk.index()] = 199;
        s.created[Category::WorldToken.index()] = 1;
        for c in Category::ALL {
            let i = c.index();
            s.live[i] = s.created[i] - s.released[i];
        }
        assert_eq!(s.total_live(), 2);
        // Report order follows `ALL` (world-token before thunk), so the
        // line is stable no matter which count happened to be set first.
        assert_eq!(s.summary(), "arena 2 live: world-token 1, thunk 1");
    }

    #[test]
    fn an_empty_arena_says_so() {
        assert_eq!(ArenaStats::default().summary(), "arena empty");
    }

    #[test]
    fn the_feature_decides_whether_counts_are_evidence() {
        // Pin the coupling: reading a zero count as "no leak" is only valid
        // where the feature is on.
        assert_eq!(enabled(), cfg!(feature = "debug"));
    }
}
