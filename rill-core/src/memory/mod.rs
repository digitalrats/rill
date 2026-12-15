//! # rill-core memory subsystem
//!
//! Centralized, RT-safe memory management for the rill ecosystem.
//!
//! - [`ChunkedVec`] — grow-safe chunked storage (the shared primitive).
//! - [`Arena`] / [`ArenaValue`] — the genericized value arena (fixed-capacity,
//!   reference-counted, copy-on-write, embedded free list).
//! - [`Stack`] / [`VecStack`] / [`FixedStack`] / [`BoundedStack`] — the operand
//!   stack a call passes its argument through.
//! - [`BufferPool`] — size-classed payload buffer pool.
//! - [`PageSource`] — the byte allocator every paged consumer carves from.
//! - [`PagePool`] — buffers as pages of that source, with a reference count.
//! - [`MemoryRegion`] / [`RegionHandle`] / [`BufferAllocator`] — chunked,
//!   reference-counted slabs for large static buffer memory.
//!
//! # Safety policy
//!
//! This module is exempt from the crate-level `#![deny(unsafe_code)]` under the
//! policy in the SP-4 design spec (§2.1): `unsafe` is only introduced with a
//! proven performance benefit, every `unsafe` block carries a `// SAFETY:`
//! invariant, and the unsafe paths are Miri-checked.

#![allow(unsafe_code)]

pub mod arena;
pub mod audit;
pub mod chunked;
pub mod pages;
pub mod pool;
pub mod region;
pub mod source;
pub mod stack;

pub use arena::{Arena, ArenaError, ArenaRef, ArenaValue};
pub use audit::{ArenaStats, Category, Origin};
pub use chunked::ChunkedVec;
pub use pages::PagePool;
pub use pool::BufferPool;
pub use region::{BufferAllocator, MemoryRegion, RegionHandle};
pub use source::{PageId, PageSource, PAGE_ALIGN};
pub use stack::{BoundedStack, FixedStack, Stack, VecStack};
