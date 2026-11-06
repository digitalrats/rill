//! The boundary representation of a rill value.
//!
//! # Why this type exists
//!
//! A [`Value`](crate::arena::Value) is NOT `Send`: it holds `ArenaRef`s into one
//! thread's arena, a `RegionHandle` over `Rc<UnsafeCell<…>>`, and a
//! `BuiltinRefCount` over `Rc<Cell<u32>>`. None of those may cross a thread
//! boundary — by the project's own rule, data crosses only through STM and actor
//! queues, and an `ArenaRef` names memory that only its owning thread can read.
//!
//! So the boundary carries THIS type instead: a flat, owning, `Send` form of the
//! values that are genuinely pure. Everything that names thread-local state
//! (buffers, opaque handles, built-in instances, dictionaries, closures,
//! thunks) is REJECTED with a named reason, because a transaction body may be
//! RE-RUN and a buffer's contents would differ on the second attempt.
//!
//! # What this is not
//!
//! It is not a serialization format. It is the minimal `Send` mirror of the pure
//! subset, produced and consumed in memory. Converting a tree costs one walk in
//! each direction; that cost is why STM/TVar traffic is expected to be modest.

use rill_core::math::Transcendental;

/// A pure value in `Send` form.
///
/// The variants mirror [`Value`](crate::arena::Value)'s PURE subset exactly. The
/// ones left out are exactly the ones that name thread-local state or that a
/// re-run could observe differently.
#[derive(Debug, Clone, PartialEq)]
pub enum SharedValue {
    /// A signed integer (`Int`).
    Int(i64),
    /// A floating-point value (`Double`).
    Double(f64),
    /// An arbitrary-precision rational (`Rational`).
    Rational(Box<num_bigint::BigInt>, Box<num_bigint::BigInt>),
    /// A string.
    String(String),
    /// A record: field order is the declaration's, so a flat vector preserves it.
    Record(Vec<SharedValue>),
    /// A sum-type constructor: its tag plus the payload values.
    Sum(u32, Vec<SharedValue>),
    /// A `newtype` wrapper's inner value.
    Newtype(Box<SharedValue>),
    /// A list, in `Cons`/`Nil` shape (so a lazy spine keeps its structure).
    Cons(Box<SharedValue>, Box<SharedValue>),
    /// The empty list.
    Nil,
    /// A map: sorted (key, value) pairs.
    Map(Vec<(SharedValue, SharedValue)>),
    /// A set: sorted elements.
    Set(Vec<SharedValue>),
    /// An immutable array: its bounds record and flat elements.
    Array {
        /// The bounds as an ordinary value (`Pair i i`).
        bounds: Box<SharedValue>,
        /// The elements in `lo..=hi` order.
        elems: Vec<SharedValue>,
    },
    /// A byte container.
    Bytes(Vec<u8>),
    /// The unit value.
    Unit,
}

/// Why a value cannot cross a thread boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotShared {
    /// A signal buffer: its page belongs to one thread's pool, and a re-run
    /// would see different samples.
    Buffer,
    /// An opaque runtime handle (`STRef`, a stream, the world token).
    Opaque,
    /// A built-in algorithm instance: stateful and arena-bound.
    Builtin,
    /// A closure: its environment is an `ArenaRef`.
    Callable,
    /// An unforced thunk: forcing it would run code in the wrong thread.
    Thunk,
    /// A string of a runtime dictionary: thread-local vtables.
    Dictionary,
    /// A primitive effect closure.
    Effect,
    /// Divergence (bottom) has no `Send` form.
    Bottom,
    /// The transaction-abandon signal never leaves a transaction.
    Retry,
}

impl NotShared {
    /// A human-readable reason, used in the error a program sees.
    pub fn reason(self) -> &'static str {
        match self {
            NotShared::Buffer => "a signal buffer belongs to one thread's page pool",
            NotShared::Opaque => "an opaque runtime handle names thread-local state",
            NotShared::Builtin => "a built-in instance is stateful and arena-bound",
            NotShared::Callable => "a closure captures thread-local arena refs",
            NotShared::Thunk => "forcing a thunk would run in the wrong thread",
            NotShared::Dictionary => "a dictionary is a thread-local vtable",
            NotShared::Effect => "a primitive effect closure is thread-local",
            NotShared::Bottom => "divergence has no value to send",
            NotShared::Retry => "`retry` never leaves its transaction",
        }
    }
}

/// Project one arena value into its `Send` form.
///
/// `get` resolves an `ArenaRef` to the value it names; the caller supplies it so
/// this module stays independent of the arena's concrete type. Returns the
/// [`NotShared`] reason for anything that may not cross.
pub fn to_shared<'a, T: Transcendental>(
    value: &crate::arena::Value<T>,
    get: &impl Fn(crate::arena::ArenaRef) -> Option<&'a crate::arena::Value<T>>,
) -> Result<SharedValue, NotShared> {
    use crate::arena::Value;
    Ok(match value {
        Value::Int(i) => SharedValue::Int(*i),
        Value::Double(d) => SharedValue::Double(*d),
        Value::Rational(r) => {
            SharedValue::Rational(Box::new(r.numer().clone()), Box::new(r.denom().clone()))
        }
        Value::String(s) => SharedValue::String(s.clone()),
        Value::Record(fields) => SharedValue::Record(
            fields
                .iter()
                .map(|f| deref(*f, get))
                .collect::<Result<_, _>>()?,
        ),
        Value::Sum(tag, fields) => SharedValue::Sum(
            *tag,
            fields
                .iter()
                .map(|f| deref(*f, get))
                .collect::<Result<_, _>>()?,
        ),
        Value::Newtype(inner) => SharedValue::Newtype(Box::new(deref(*inner, get)?)),
        Value::Cons(head, tail) => {
            SharedValue::Cons(Box::new(deref(*head, get)?), Box::new(deref(*tail, get)?))
        }
        Value::Nil => SharedValue::Nil,
        Value::Map { pairs } => SharedValue::Map(
            pairs
                .iter()
                .map(|(k, v)| Ok((deref(*k, get)?, deref(*v, get)?)))
                .collect::<Result<_, NotShared>>()?,
        ),
        Value::Set { elems } => SharedValue::Set(
            elems
                .iter()
                .map(|e| deref(*e, get))
                .collect::<Result<_, _>>()?,
        ),
        Value::Array { bounds, elems } => SharedValue::Array {
            bounds: Box::new(deref(*bounds, get)?),
            elems: elems
                .iter()
                .map(|e| deref(*e, get))
                .collect::<Result<_, _>>()?,
        },
        Value::Bytes(b) => SharedValue::Bytes((**b).clone()),
        Value::Void => SharedValue::Unit,
        Value::Buffer(_) => return Err(NotShared::Buffer),
        Value::Opaque(_) => return Err(NotShared::Opaque),
        Value::Builtin { .. } => return Err(NotShared::Builtin),
        Value::Callable { .. } | Value::ThunkCell(_) => return Err(NotShared::Callable),
        Value::BuiltinCallable { .. } => return Err(NotShared::Effect),
        Value::Dictionary { .. } => return Err(NotShared::Dictionary),
        Value::Bottom => return Err(NotShared::Bottom),
        Value::Retry => return Err(NotShared::Retry),
    })
}

/// Follow one `ArenaRef` and project what it names.
fn deref<'a, T: Transcendental>(
    r: crate::arena::ArenaRef,
    get: &impl Fn(crate::arena::ArenaRef) -> Option<&'a crate::arena::Value<T>>,
) -> Result<SharedValue, NotShared> {
    match get(r) {
        Some(v) => to_shared(v, get),
        // A dangling ref has no value to send; treating it as divergence keeps
        // the failure loud rather than inventing one.
        None => Err(NotShared::Bottom),
    }
}

/// Rebuild an arena value from its boundary form.
///
/// The caller supplies `alloc`, which stores a value and returns its ref; the
/// reconstruction therefore lands in the CALLING thread's arena.
pub fn from_shared<T: Transcendental>(
    value: &SharedValue,
    alloc: &mut impl FnMut(crate::arena::Value<T>) -> Option<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    use crate::arena::Value;
    let v = match value {
        SharedValue::Int(i) => Value::Int(*i),
        SharedValue::Double(d) => Value::Double(*d),
        SharedValue::Rational(n, d) => Value::Rational(Box::new(num_rational::BigRational::new(
            (**n).clone(),
            (**d).clone(),
        ))),
        SharedValue::String(s) => Value::String(s.clone()),
        SharedValue::Record(fields) => Value::Record(rebuild(fields, alloc)?),
        SharedValue::Sum(tag, fields) => Value::Sum(*tag, rebuild(fields, alloc)?),
        SharedValue::Newtype(inner) => Value::Newtype(from_shared(inner, alloc)?),
        SharedValue::Cons(h, t) => Value::Cons(from_shared(h, alloc)?, from_shared(t, alloc)?),
        SharedValue::Nil => Value::Nil,
        SharedValue::Map(pairs) => {
            let mut out = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                out.push((from_shared(k, alloc)?, from_shared(v, alloc)?));
            }
            Value::Map { pairs: out }
        }
        SharedValue::Set(elems) => Value::Set {
            elems: rebuild(elems, alloc)?,
        },
        SharedValue::Array { bounds, elems } => Value::Array {
            bounds: from_shared(bounds, alloc)?,
            elems: rebuild(elems, alloc)?,
        },
        SharedValue::Bytes(b) => Value::Bytes(Box::new(b.clone())),
        SharedValue::Unit => Value::Void,
    };
    alloc(v)
}

/// Rebuild a vector of child values.
fn rebuild<T: Transcendental>(
    items: &[SharedValue],
    alloc: &mut impl FnMut(crate::arena::Value<T>) -> Option<crate::arena::ArenaRef>,
) -> Option<Vec<crate::arena::ArenaRef>> {
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        out.push(from_shared(it, alloc)?);
    }
    Some(out)
}
