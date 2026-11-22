//! # Operand stack — how a call passes its argument
//!
//! An instruction CONSUMES its operands from the top of a stack and LEAVES its
//! result there. That one sentence is the whole model, and it is what the value
//! track uses instead of numbered registers.
//!
//! # Why a stack and not registers
//!
//! Registers were the previous carrier for the same values, and they disagreed
//! with the evaluation model in three measurable ways:
//!
//! - **Capacity was derived from INSTRUCTION COUNT, not from nesting.** The
//!   register number was a bump counter that never reused a slot, so the store
//!   had to size itself to "how many instructions exist" and the call scratch to
//!   `max_call_depth * max_fragment_regs` — a PRODUCT. On the programs measured
//!   for this crate that product is what made a `show` of one value ask for tens
//!   of thousands of arena slots.
//! - **A fragment had no notion of "how much is live".** The IR already computes
//!   each block's entry and exit depth ([`ValueInstr::stack_effect`]), but the
//!   executor never read it, so the two could not be checked against each other.
//! - **Call and return were not symmetric.** The argument arrived through the
//!   fragment's "leading register" while the result left through `result_reg` and
//!   the caller's `dst`: two coordinates for one operation. Several bugs in this
//!   crate were the two coordinates disagreeing.
//!
//! [`ValueInstr::stack_effect`]: crate::ir::ValueInstr::stack_effect
//!
//! # The trait
//!
//! [`Stack`] is deliberately five methods. Anything that lets a caller address an
//! arbitrary slot would bring back the model it replaces, so there is no
//! `get(i)` here.
//!
//! [`Stack::pick`] is not that: it reads the `depth`-th value from the TOP, so
//! its address is relative to the current frame and stops existing when the frame
//! is truncated. That is the operation a match arm needs — a guard reads the
//! values bound by its pattern WITHOUT consuming them, then the arm body reads
//! them again, and only then does the frame go away.
//!
//! # Choosing an implementation
//!
//! All three implement the same trait, monomorphically; the choice is made where
//! the stack is created, so no dynamic dispatch reaches the execution path.
//!
//! - [`VecStack`] — the simplest correct one. Allocates, so it is the reference
//!   the other two are tested against, and it is what a caller uses when it does
//!   not know the bound.
//! - [`FixedStack`] — a pre-allocated array with a fill pointer: no allocation,
//!   no growth, `push` answers `false` when full. This is the RT path.
//! - [`BoundedStack`] — a `Vec` with a ceiling, for a world whose bound is
//!   computed when it is seated rather than at compile time. Growth stops at the
//!   ceiling instead of silently succeeding, so a runaway program is reported
//!   rather than allowed to allocate without limit.

/// A LIFO store of a call's operands.
///
/// `T: Copy` because every value on this stack is an arena reference (a `u32`
/// index) or a small scalar; a stack of owned values would need drop glue per
/// `pop`, which is exactly the bookkeeping the arena already does through its
/// reference counts.
pub trait Stack<T: Copy> {
    /// How many values are on the stack: the current frame's end.
    ///
    /// A caller records this before a call and hands it back to
    /// [`truncate`](Self::truncate) afterwards, so "the frame I pushed" needs no
    /// separate mark type.
    fn len(&self) -> usize;

    /// Push one value. `false` means there was no room and nothing was pushed.
    ///
    /// A `false` is a RESOURCE OUTCOME, not a programming error: the RT contract
    /// reports exhaustion as a latched error rather than panicking, so the
    /// failure is answered, not asserted.
    fn push(&mut self, v: T) -> bool;

    /// Remove and return the top value, or `None` when the stack is empty.
    fn pop(&mut self) -> Option<T>;

    /// Read the value `depth` slots below the top WITHOUT removing it.
    ///
    /// `0` is the top. `None` when `depth >= len()`.
    ///
    /// This is a relative address, not an index into a store: the value it names
    /// is only expressible while its frame is on the stack, which is what makes
    /// it a stack operation rather than the register model in disguise.
    fn pick(&self, depth: usize) -> Option<T>;

    /// Drop everything above `len`, restoring an earlier frame.
    ///
    /// Used when a call yields no result and execution continues (a bottom
    /// propagates through the value track rather than aborting it), and when a
    /// match arm that did not apply releases the bindings it had pushed.
    fn truncate(&mut self, len: usize);
}

/// The reference implementation: a `Vec` that grows as needed.
///
/// Allocating, so not for the RT path — but it is the definition the other
/// implementations are checked against, and the natural choice when a caller
/// does not know the bound up front.
#[derive(Debug, Clone, Default)]
pub struct VecStack<T> {
    items: Vec<T>,
}

impl<T> VecStack<T> {
    /// An empty stack.
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    /// An empty stack with room for `capacity` values before it reallocates.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
        }
    }

    /// The values currently on the stack, bottom first.
    pub fn as_slice(&self) -> &[T] {
        &self.items
    }
}

impl<T: Copy> Stack<T> for VecStack<T> {
    #[inline]
    fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    fn push(&mut self, v: T) -> bool {
        self.items.push(v);
        true
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    #[inline]
    fn pick(&self, depth: usize) -> Option<T> {
        let i = self.items.len().checked_sub(depth + 1)?;
        self.items.get(i).copied()
    }

    fn truncate(&mut self, len: usize) {
        self.items.truncate(len);
    }
}

/// A pre-allocated stack with a fill pointer: no allocation, no growth.
///
/// The RT path. `push` answers `false` when the array is full, which the caller
/// turns into the same latched `ProcessError` an exhausted arena produces.
#[derive(Debug, Clone)]
pub struct FixedStack<T, const N: usize> {
    items: [T; N],
    len: usize,
}

impl<T: Copy + Default, const N: usize> FixedStack<T, N> {
    /// An empty stack over `N` pre-allocated slots.
    pub fn new() -> Self {
        Self {
            items: [T::default(); N],
            len: 0,
        }
    }
}

impl<T: Copy + Default, const N: usize> Default for FixedStack<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default, const N: usize> Stack<T> for FixedStack<T, N> {
    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn push(&mut self, v: T) -> bool {
        if self.len == N {
            return false;
        }
        self.items[self.len] = v;
        self.len += 1;
        true
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(self.items[self.len])
    }

    #[inline]
    fn pick(&self, depth: usize) -> Option<T> {
        let i = self.len.checked_sub(depth + 1)?;
        Some(self.items[i])
    }

    fn truncate(&mut self, len: usize) {
        if len < self.len {
            self.len = len;
        }
    }
}

/// A `Vec`-backed stack with a ceiling, for a bound known only at run time.
///
/// A world seats itself for a compiled program, so the deepest operand stack is
/// a seat-time number, not a compile-time constant. This stack grows up to
/// `limit` values and refuses beyond it — the refusal is answerable through
/// `push`'s `false`, so a program that needs more is REPORTED rather than allowed
/// to allocate without bound (the same reason the arena has a page ceiling).
#[derive(Debug, Clone, Default)]
pub struct BoundedStack<T> {
    items: Vec<T>,
    limit: usize,
}

impl<T> BoundedStack<T> {
    /// An empty stack that refuses to grow beyond `limit` values.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            items: Vec::new(),
            limit,
        }
    }

    /// The ceiling.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// The values currently on the stack, bottom first.
    pub fn as_slice(&self) -> &[T] {
        &self.items
    }
}

impl<T: Copy> Stack<T> for BoundedStack<T> {
    #[inline]
    fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    fn push(&mut self, v: T) -> bool {
        if self.items.len() == self.limit {
            return false;
        }
        self.items.push(v);
        true
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    #[inline]
    fn pick(&self, depth: usize) -> Option<T> {
        let i = self.items.len().checked_sub(depth + 1)?;
        self.items.get(i).copied()
    }

    fn truncate(&mut self, len: usize) {
        self.items.truncate(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three implementations must agree on every operation, or the two fast
    /// paths are not the same stack as the reference one.
    ///
    /// The sequence walks the shapes the value track actually uses: push past a
    /// frame, read below the top without consuming (`pick`), consume a few, then
    /// restore an earlier frame. The two sides are DIFFERENT implementations, so
    /// they are separate type parameters.
    fn assert_same_behaviour<A: Stack<u32>, B: Stack<u32>>(mut a: A, mut b: B) {
        for v in 0..5u32 {
            assert!(a.push(v), "push {v}");
            assert!(b.push(v), "push {v}");
            for depth in 0..=(v as usize) {
                assert_eq!(a.pick(depth), b.pick(depth), "pick {depth} after {v}");
            }
        }
        assert_eq!(a.len(), b.len());
        // `pick` past the end answers `None` in both, never panics.
        assert_eq!(a.pick(99), b.pick(99));
        assert_eq!(a.pick(5), None);
        // Read WITHOUT consuming: the length is unchanged.
        assert_eq!(a.pick(0), Some(4));
        assert_eq!(a.len(), b.len());
        // Consume down to a frame boundary.
        for _ in 0..3 {
            assert_eq!(a.pop(), b.pop());
        }
        assert_eq!(a.len(), 2);
        // Restore the frame that was there when only 1 value had been pushed.
        a.truncate(1);
        b.truncate(1);
        assert_eq!(a.len(), 1);
        assert_eq!(a.pick(0), Some(0));
    }

    #[test]
    fn all_implementations_agree() {
        assert_same_behaviour(VecStack::<u32>::new(), BoundedStack::<u32>::with_limit(64));
        assert_same_behaviour(VecStack::<u32>::new(), FixedStack::<u32, 64>::new());
        assert_same_behaviour(
            BoundedStack::<u32>::with_limit(64),
            FixedStack::<u32, 64>::new(),
        );
    }

    #[test]
    fn pick_is_a_depth_relative_to_the_top() {
        // The same value has different depths as the frame grows, which is what
        // makes `pick` a stack address and not a slot index.
        let mut s = VecStack::<u32>::new();
        s.push(10);
        assert_eq!(s.pick(0), Some(10));
        s.push(20);
        assert_eq!(s.pick(0), Some(20), "the top is the last push");
        assert_eq!(s.pick(1), Some(10), "the earlier value is one deeper");
        assert_eq!(s.pick(2), None, "there is no third value");
    }

    #[test]
    fn an_empty_stack_answers_none_and_pops_nothing() {
        for pop in [
            Stack::pop(&mut VecStack::<u32>::new()),
            Stack::pop(&mut BoundedStack::<u32>::with_limit(4)),
            Stack::pop(&mut FixedStack::<u32, 4>::new()),
        ] {
            assert_eq!(pop, None);
        }
        assert_eq!(VecStack::<u32>::new().pick(0), None);
    }

    #[test]
    fn a_fixed_stack_refuses_rather_than_grows() {
        // The RT contract: no allocation, and "full" is an ANSWER the caller
        // reports, not a panic and not a silent success.
        let mut s = FixedStack::<u32, 2>::new();
        assert!(s.push(1));
        assert!(s.push(2));
        assert!(!s.push(3), "a third push must be refused");
        assert_eq!(s.len(), 2, "a refused push leaves the stack unchanged");
        assert_eq!(s.pick(0), Some(2), "and does not disturb the contents");
    }

    #[test]
    fn a_bounded_stack_refuses_at_its_ceiling() {
        let mut s = BoundedStack::<u32>::with_limit(2);
        assert!(s.push(1));
        assert!(s.push(2));
        assert!(!s.push(3));
        assert_eq!(s.len(), 2);
        // Popping frees room again, so a recycling program is never refused for
        // having been deep once.
        assert_eq!(s.pop(), Some(2));
        assert!(s.push(3));
    }

    #[test]
    fn truncate_never_grows() {
        // `truncate` restores a frame; it cannot invent values. Asking for more
        // than the current length is a no-op in every implementation.
        let mut v = VecStack::<u32>::new();
        v.push(1);
        v.truncate(99);
        assert_eq!(v.len(), 1);

        let mut f = FixedStack::<u32, 4>::new();
        assert!(f.push(1));
        f.truncate(99);
        assert_eq!(f.len(), 1);

        let mut b = BoundedStack::<u32>::with_limit(4);
        assert!(b.push(1));
        b.truncate(99);
        assert_eq!(b.len(), 1);
    }

    #[test]
    fn truncate_to_zero_empties_the_frame() {
        let mut s = BoundedStack::<u32>::with_limit(8);
        assert!(s.push(7));
        assert!(s.push(8));
        s.truncate(0);
        assert_eq!(s.len(), 0);
        assert_eq!(s.pick(0), None);
    }
}
