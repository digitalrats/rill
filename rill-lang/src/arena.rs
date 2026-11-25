//! Value arena — rill-lang's value heap, backed by the generic allocator in
//! [`rill_core::memory`].
//!
//! The arena machinery ([`Arena`], [`ArenaRef`], [`ArenaError`], [`BufferPool`])
//! now lives in `rill_core::memory`; this module keeps the language's value
//! model ([`Value`], [`ValueKind`]) and its [`ArenaValue`] implementation, and
//! re-exports the allocator types so existing `rill_lang::arena::*` paths keep
//! working.

pub use rill_core::memory::{Arena, ArenaError, ArenaRef, ArenaValue, BufferPool};

/// Call-by-need state of a thunk cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThunkState {
    /// Not yet forced.
    Unforced,
    /// Being forced right now (black hole: re-entry ⇒ bottom).
    Forcing,
    /// Forced to WHNF; the memoized result ref.
    Forced(ArenaRef),
    /// Divergent; the value is bottom.
    Bottom,
}

/// Constructor tag of `False` in the Prelude's `data Bool = False | True`.
///
/// The tag is the constructor's DECLARATION position (Haskell 2010 §4.1.1:
/// `False` is the first alternative), so `False` is `0` and `True` is `1`.
/// Nothing in the value model treats a `Bool` specially: these constants exist
/// only so the few compiler primitives that produce a boolean (`ValueCompare`,
/// `member`, `atEnd`, `show_bool`) build the right `Value::Sum`.
pub const BOOL_FALSE_TAG: u32 = 0;
/// Constructor tag of `True` in the Prelude's `data Bool = False | True`.
pub const BOOL_TRUE_TAG: u32 = 1;

/// Constructor tag of `[]` in `data List a = [] | a : [a]`.
///
/// The spine is NOT a `Value::Sum`: the tail is a thunk, which is what makes an
/// infinite list representable, so the list owns the dedicated lazy variants
/// [`Value::Nil`] and [`Value::Cons`]. These constants state the DECLARED
/// constructor order (Haskell 2010 §3.7: `[]` is the first alternative), so a
/// pattern match reports the same index a `Sum` would carry.
pub const LIST_NIL_TAG: u32 = 0;
/// Constructor tag of `:` in `data List a = [] | a : [a]`.
pub const LIST_CONS_TAG: u32 = 1;

/// The kind of a [`Value`], used for runtime dispatch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueKind {
    /// Signed integer value.
    Int,
    /// Floating-point value.
    Double,
    /// String value.
    String,
    /// Sum-type constructor invocation with a payload of arena refs.
    Sum,
    /// A callable value (unified closure/thunk): captured environment record,
    /// body fragment id, and an optional memo cell.
    Callable,
    /// First-class list of element arena refs.
    List,
    /// First-class map of sorted (key, value) arena ref pairs.
    Map,
    /// First-class set of sorted element arena refs.
    Set,
    /// First-class immutable array: bounds + flat elements.
    Array,
    /// A real byte container (the `ByteArray#` payload).
    Bytes,
    /// The unit value.
    Void,
    /// A first-class signal buffer (see [`Value::Buffer`]).
    Buffer,
    /// Divergent computation (bottom); propagates through strict ops.
    Bottom,
    /// A lazy cons cell (head + lazy tail).
    Cons,
    /// The empty lazy list.
    Nil,
    /// An opaque primitive handle (`World`, `STState`, `STRef`). Source code
    /// can neither construct nor inspect one; only compiler primitives do.
    Opaque,
}

/// The primitive a [`Value::BuiltinCallable`] runs.
///
/// Two families share ONE callable shape, because both are curried primitives:
/// an effect (the ST/region operations, which take the region token last) and a
/// built-in value operation (`map`, `cons`, `head`, …). What a caller observes
/// is the same — apply it once per argument, and the last application runs it —
/// so the distinction is the interpreter's, not the value's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimOp {
    /// A value-track built-in (`ValueBuiltinOp`): `map`, `cons`, `show_int`, …
    Value(crate::ir::ValueBuiltinOp),
    /// An effect operation (`ValueEffectOp`): `runST`, `newSTRef`, …
    Effect(crate::ir::ValueEffectOp),
}

impl PrimOp {
    /// How many arguments this primitive consumes before it runs.
    ///
    /// The two families answer from their own tables; this is the ONE place a
    /// caller asks, so "has this callable received enough?" cannot disagree
    /// between them.
    pub fn arity(self) -> usize {
        match self {
            // Effect operations take their operands and then the region token;
            // the token is supplied by the call site, not by a source argument,
            // so the count is the OPERAND count.
            PrimOp::Effect(op) => op.operand_arity(),
            PrimOp::Value(op) => op.arity(),
        }
    }
}

/// One method slot of a [`DictDesc`](crate::ir::DictDesc).
///
/// A slot is **positional**: its index is the method's index in
/// [`TypeclassInfo::methods`](crate::types::ty::TypeclassInfo::methods), decided
/// statically by the compiler. There are no names here — names live in the
/// compiler, never in the runtime value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DictSlot {
    /// A compiled method fragment (a user instance equation, a class default
    /// body, or a selector). Indexes the existing `Ir::fragments` table,
    /// exactly like [`Value::Callable`]'s `fragment` field.
    Fragment {
        /// Index into [`Ir::fragments`](crate::ir::Ir::fragments).
        fragment: u32,
    },
    /// A primitive kernel: comparison, scalar arithmetic, buffer element-wise.
    /// A primitive method has no source body, so its slot names the operation
    /// instead of a fragment.
    Kernel(KernelId),
}

/// A primitive **operation** the interpreter can execute as a dictionary
/// method (see [`DictSlot::Kernel`]).
///
/// This is deliberately one variant per primitive operation, **not** one per
/// class method: `(+)` for `Int`, for `Double` and for a buffer all select
/// [`KernelId::Add`], and a new class that reuses existing operations does not
/// grow the enum. The compiler maps `(class, method)` to a kernel through
/// `TypeEnv`, so the runtime value stays a positional vtable.
///
/// The variant names mirror the operation, not the class: the whole
/// `Eq`/`Ord` comparison family (which the interpreter already runs through
/// `ValueCompare`/`CmpOp`) is here as the six predicates plus the three-way
/// [`KernelId::Compare`], and the numeric family covers both the scalar
/// instructions and the whole-buffer kernels — a kernel implementation
/// dispatches on its operand kinds, so `Add` serves `Num Double` and
/// `Num (FixedBuffer a)` alike.
///
/// **Implementation status.** Every variant is executable. `Eq`/`Ne`/`Lt`/`Gt`/
/// `Le`/`Ge` map to `ValueCompare`, `Add`/`Sub`/`Mul`/`Div` to the `ValueAdd`
/// family and `ValueBufferBin`, `Compare` to `ValueCompare3`, `FromInteger` to
/// `ValueFromInteger`, and `Negate`/`Abs`/`Signum`/`Recip` to the
/// `ValueNegate`/`ValueAbs`/`ValueSignum`/`ValueRecip` family — each of which
/// dispatches on its OPERAND (scalar track or whole buffer), so one instruction
/// serves `Num Double` and `Num (FixedBuffer a)` alike. Design §3.9's gap list
/// is therefore empty ([`has_instruction`](crate::kernels::has_instruction)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KernelId {
    /// `(==)`: structural equality (`ValueCompare`/`CmpOp::Eq`).
    Eq,
    /// `(/=)`: structural inequality (`ValueCompare`/`CmpOp::Ne`).
    Ne,
    /// `(<)`: ordering predicate (`ValueCompare`/`CmpOp::Lt`).
    Lt,
    /// `(>)`: ordering predicate (`ValueCompare`/`CmpOp::Gt`).
    Gt,
    /// `(<=)`: ordering predicate (`ValueCompare`/`CmpOp::Le`).
    Le,
    /// `(>=)`: ordering predicate (`ValueCompare`/`CmpOp::Ge`).
    Ge,
    /// `compare`: the three-way order as an `Int` (`-1`/`0`/`1`) over the same
    /// total order the predicates use (`ValueCompare3`).
    Compare,
    /// `(+)`: addition, scalar or whole-buffer element-wise.
    Add,
    /// `(-)`: subtraction, scalar or whole-buffer element-wise.
    Sub,
    /// `(*)`: multiplication, scalar or whole-buffer element-wise.
    Mul,
    /// `(/)`: division, scalar or whole-buffer element-wise.
    Div,
    /// `negate`: unary minus, scalar or whole-buffer (`ValueNegate`).
    Negate,
    /// `abs`: absolute value, scalar or whole-buffer (`ValueAbs`).
    Abs,
    /// `signum`: sign as `-1`/`0`/`1` of the same type (`ValueSignum`).
    Signum,
    /// `fromInteger`: widen an `Int`/`Integer` operand to the instance's type
    /// (`ValueFromInteger`). Literal elaboration needs it.
    FromInteger,
    /// `fromRational`: convert an exact `Rational` operand to the instance's
    /// type. Fractional literal elaboration needs it.
    FromRational,
    /// `recip`: `1 / x` (`ValueRecip`).
    Recip,
    /// `toEnum`: `Int -> a` (Report §6.3.4). For the numeric instances this is
    /// the widening `Int -> Int`/`Integer`, i.e. the SAME conversion
    /// `fromInteger` performs, so the kernel reuses `ValueFromInteger`.
    ToEnum,
    /// `fromEnum`: `a -> Int`, the narrowing companion. `Int`/`Integer` both fit
    /// `Int` for representable values; an out-of-range `Integer` is the Report's
    /// runtime error, not a silent wrap.
    FromEnum,
    /// `quot`: integer division truncated toward zero (Report §6.4.2).
    Quot,
    /// `rem`: the remainder of `quot`, carrying the dividend's sign.
    Rem,
    /// `div`: integer division truncated toward negative infinity.
    IntDiv,
    /// `mod`: the remainder of `div`, carrying the divisor's sign.
    Mod,
    /// `toInteger`: widen the instance's integer to `Integer`. Exact — no
    /// rounding, no truncation — so it reuses `ValueFromInteger`'s conversion.
    ToInteger,
}

/// The shared handle count of one built-in instance.
///
/// This is `Rc<Cell<u32>>` PLUS a `Drop`: the last count owner to disappear
/// marks the instance's table slot free. A plain `Rc<Cell<u32>>` would need
/// every drop site to remember to check the count, and the arena's own release
/// path (`visit_refs` + `detach_payload`) is not one of the interpreter's
/// `drop_value_children` sites — a hook there silently never fired (measured:
/// counts were identical with the hook removed).
/// The shared handle count of one built-in instance.
///
/// Cloning acquires, dropping releases, and the world reconciles its table
/// against this count: an instance whose count is zero has no value referring to
/// it and its slot may be freed. That reconciliation is what the world does, so
/// the value needs no back-reference to it.
#[derive(Debug)]
pub struct BuiltinRefCount {
    /// Live handle count, shared by every `Value::Builtin` over the instance.
    count: std::rc::Rc<std::cell::Cell<u32>>,
}

impl BuiltinRefCount {
    /// The count for a fresh instance.
    ///
    /// There is NO separate counter to keep in step with anything: the number of
    /// live handles is exactly `strong_count - 1` (the instance table holds one
    /// of the `Rc`s, every live `Value::Builtin` holds another). Deriving it
    /// this way is what makes the release unmissable — a hand-maintained counter
    /// has to be bumped at every minting point, and the arena's own `copy`
    /// (which bumps a SLOT's rc without cloning the `Value`) is not one of them.
    /// Measured with a counter: 2 owners where 1 existed, then 0 where 1.
    pub(crate) fn fresh() -> Self {
        Self {
            count: std::rc::Rc::new(std::cell::Cell::new(0)),
        }
    }

    /// The current live handle count (zero means nothing can reach it).
    pub fn handles(&self) -> u32 {
        self.count.get()
    }
}

impl Clone for BuiltinRefCount {
    fn clone(&self) -> Self {
        // A cloned `Value` is a new live handle: this is the ONE place the
        // count grows, because a `Value` only ever reaches a new slot by being
        // cloned into it. `arena.copy` shares an existing slot and so copies
        // nothing — it must not count.
        self.count.set(self.count.get() + 1);
        Self {
            count: self.count.clone(),
        }
    }
}

impl Drop for BuiltinRefCount {
    fn drop(&mut self) {
        self.count.set(self.count.get().saturating_sub(1));
    }
}

/// A heap value stored in an [`Arena`] slot.
#[derive(Debug, Clone)]
pub enum Value<T: rill_core::math::Transcendental> {
    /// The UNLIFTED `Int#` payload.
    ///
    /// This is the unboxed machine word, NOT the lifted `Int` — `data Int = I#
    /// Int#`. A lifted `Int` is `Value::Sum(I_HASH, [IntHash])`, exactly as
    /// `Integer` is `Sum(IS | IP | IN, […])`. GHC 9.10.3 keeps the two types
    /// apart (`:kind Int#` is `TYPE IntRep`; `[Int#]` is "Expected a lifted
    /// type"), and so must rill: the variant name follows the REPORT's spelling
    /// (`Int#`), with `Hash` for the `#` Rust identifiers cannot contain.
    IntHash(i64),
    /// The UNLIFTED `Double#` payload — the unboxed machine double, NOT the
    /// lifted `Double` (`data Double = D# Double#`).
    DoubleHash(f64),
    /// The UNLIFTED `Char#` payload — a code point.
    ///
    /// GHC measures `Char#` and `Int#` as DIFFERENT unlifted types
    /// (`f :: Char# -> Int#; f c = c` is "Couldn't match expected type 'Int#'").
    /// The variant that used to stand here shared `Int`, which made `chr`/`ord`
    /// conversions rather than a constructor and its projection.
    CharHash(u32),
    // `Integer` has NO leaf: it is `Value::Sum(IS | IP | IN, [payload])`
    // (GHC's `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`). The
    // leaf variant that used to stand here gave one concept two runtime
    // representations, which is the defect this change removes.
    /// String payload.
    String(String),
    /// Constructor index plus one arena ref per constructor argument.
    ///
    /// Every Haskell 2010 data value is this shape, `Bool` included: a
    /// boolean is `Sum(0, [])` (`False`) or `Sum(1, [])` (`True`). Nullary
    /// constructors own no children, so the payload vector is empty.
    Sum(u32, Vec<ArenaRef>),
    /// A callable value: captured env + body fragment + optional memo cell.
    /// `cell: None` = eager closure (no memo); `cell: Some(c)` = lazy thunk
    /// (memoized, call-by-need). Unifies the former `Closure` and `Thunk`.
    Callable {
        /// Body fragment to run on call (or on forcing for a lazy cell).
        fragment: u32,
        /// Captured environment record — the CLOSURE CONTEXT only: exactly the
        /// free variables the body captures, never an argument.
        env: ArenaRef,
        /// The ONE argument a suspended application carries.
        ///
        /// Separate from `env` by construction: every function in this language
        /// is unary (Haskell 2010 §4.3.3), so an environment that also held the
        /// argument forced `run_call` to split the record at the fragment's
        /// capture count — a boundary a mis-built record silently moved, making
        /// the callee read a capture as an argument.
        ///
        /// `None` for an EAGER closure (a function value awaiting application)
        /// and for a thunk whose caller supplied no argument ref.
        arg: Option<ArenaRef>,
        /// Memo/black-hole cell (ref to `Value::ThunkCell`), if lazy.
        cell: Option<ArenaRef>,
    },
    /// A first-class map: sorted (key, value) ref pairs.
    Map {
        /// Sorted (key, value) arena ref pairs.
        pairs: Vec<(ArenaRef, ArenaRef)>,
    },
    /// A first-class set: sorted element refs.
    Set {
        /// Sorted element arena refs.
        elems: Vec<ArenaRef>,
    },
    /// A first-class immutable array: stored bounds as an ordinary value (a
    /// `Pair i i` record where each index is an `Int`; a matrix's index type
    /// is itself `Pair Int Int`, so its bounds nest as
    /// `Pair (Pair Int Int) (Pair Int Int)`) plus flat elements in `lo..=hi`
    /// order, row-major for multi-dim arrays. Boxed and strict: the elements
    /// are arena refs (like [`Value::Set`]).
    Array {
        /// Stored bounds as an ordinary value (`Pair i i`).
        bounds: ArenaRef,
        /// Flat elements, row-major for multi-dim, in `lo..=hi` order.
        elems: Vec<ArenaRef>,
    },
    /// A real byte container — the `ByteArray#` payload a literal constructor
    /// will carry (design 2026-11-02 §2.6).
    ///
    /// The bytes ARE the magnitude, big-endian over whole 8-byte limbs, and they
    /// carry no arithmetic of their own: every operation decodes to `BigInt`
    /// first, so `ByteArray#` and `Integer` cannot disagree about a magnitude.
    /// Boxed: a `Vec<u8>` is 24 bytes and would push the
    /// enum past its 48-byte ceiling.
    Bytes(Box<Vec<u8>>),
    /// The CELL sentinel: an unwritten or absent cell's placeholder.
    ///
    /// This is NOT the unit value `()`. `()` is an ordinary declared nullary
    /// constructor — `data () = ()`, so its value is `Sum(0, [])`, built by
    /// the interpreter's `alloc_unit`. This variant exists for the do-block
    /// machinery, which starts a cell empty and has `ValueReadCell` map the
    /// empty state to `0.0`; treating it as `()` made `value_reg_ctor` answer
    /// `None`, so `case () of { () -> … }` fell through to the nonexhaustive
    /// fault.
    Void,
    /// A first-class signal buffer: the PAGE itself, as a region handle.
    ///
    /// The handle IS the page (backing slab + offset + length) behind an `Rc`,
    /// so owning the value owns the page — there is no id and no side table. A
    /// buffer created inside a call frame therefore cannot address another
    /// frame's memory (that was OD-77, when this was a register index).
    Buffer(rill_core::memory::RegionHandle<T>),
    /// The force-state cell behind a thunk (rc 1; mutated by forcing).
    ThunkCell(ThunkState),
    /// Divergent computation (bottom); propagates through strict ops.
    Bottom,
    /// A lazy cons cell: `head` and `tail` (a thunk, another cons, or Nil).
    /// The tail is deliberately NOT forced — this is what makes infinite
    /// sequences representable.
    Cons(ArenaRef, ArenaRef),
    /// The empty lazy list.
    Nil,
    /// An opaque primitive handle: a runtime token whose payload is meaningful
    /// only to the compiler-provided primitive that produced it. `World` is
    /// the real-world token (id `0`), `STState` a region token (the region id),
    /// and `STRef` a cell handle (a global cell-table index). Source programs
    /// can name opaque types but never construct, project, or match a value of
    /// one — so an `Opaque` payload never escapes into user-visible structure.
    Opaque(u32),
    /// A first-class EFFECT closure: a primitive effect (`newSTRef`, …) applied
    /// to its captured arguments. `env` is the arena record holding those
    /// arguments in application order (like [`Value::Callable`]'s env, the
    /// value owns its env ref). Applying it to its final argument — the STState
    /// token threading the region — runs the effect in the interpreter.
    BuiltinCallable {
        /// The primitive this callable will run once it has all its arguments.
        op: PrimOp,
        /// Captured argument record, in APPLICATION order (owns its field refs).
        ///
        /// A curried primitive gains one field per application, so this list is
        /// exactly `arity()`-long when the call finally runs.
        env: ArenaRef,
        /// The memo cell of an application SUSPENDED in `Mode::Complete`.
        ///
        /// `Some(cell)` is GHC's `\u []` (an updatable thunk); `None` is the
        /// evaluated value. OWNED by this callable exactly as
        /// `Value::Callable` owns its cell, so `visit_refs` and
        /// `drop_value_children` must both visit it.
        cell: Option<ArenaRef>,
    },
    /// The `retry` signal inside an STM transaction.
    ///
    /// GHC's `retry` is the primitive `retry#`, which never returns to its
    /// continuation, so `retry >> m` never runs `m` (measured on 9.10.3). An
    /// interpreter has no such primitive; carrying the signal as a VALUE lets it
    /// be produced like any other and detected at the one point that would
    /// otherwise continue — the end of the instruction that produced it.
    Retry,
    /// A live built-in algorithm instance: a handle into the world's growing
    /// instance table.
    ///
    /// An instance is NOT a compile-time table row addressed by the IR; it is a
    /// VALUE created by execution, so a program that never executes a call site
    /// creates nothing. The payload is an index rather than the algorithm
    /// itself because [`Value`] must be `Clone` and a `Box<dyn …>` is not —
    /// the same shape [`Value::Opaque`] and [`Value::Callable`]'s `fragment`
    /// already use.
    Builtin {
        /// Index into `WorldState::builtins`.
        instance: u32,
        /// The instance's shared handle count.
        ///
        /// An instance is freed when the LAST value over it dies — the same
        /// rule `Value::Buffer`'s page follows. Holding the count is also what
        /// makes the release unmissable: every drop path (arena `drop_ref`,
        /// register cleanup, a region exit) drops a `Value`, and the count's
        /// `Drop` runs there. That matters because the arena's release path
        /// calls `visit_refs`/`detach_payload`, not the interpreter's
        /// `drop_value_children`.
        refs: crate::arena::BuiltinRefCount,
    },
}

/// The `f32` view of a value.
///
/// The engine is generic over `T` because a buffer carries a typed
/// [`RegionHandle<T>`](rill_core::memory::RegionHandle), but almost every
/// consumer works with the `f32` instantiation. This alias keeps those call
/// sites readable.
pub type Value32 = Value<f32>;

impl<T: rill_core::math::Transcendental> PartialEq for Value<T> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            // Two buffers are the same value only when they name the SAME page.
            (Value::Buffer(a), Value::Buffer(b)) => a.same_page(b),
            // Everything else compares as before; the remaining variants hold no
            // `T`-typed data, so this defers to a structural comparison of the
            // non-buffer shapes.
            (a, b) => match (non_buffer_key(a), non_buffer_key(b)) {
                (Some(x), Some(y)) => x == y,
                _ => false,
            },
        }
    }
}

/// A comparable projection of a non-buffer value, used by the hand-written
/// `PartialEq` above. `None` for a buffer, which compares by page identity.
fn non_buffer_key<T: rill_core::math::Transcendental>(v: &Value<T>) -> Option<String> {
    match v {
        Value::Buffer(_) => None,
        other => Some(format!("{other:?}")),
    }
}

impl<T: rill_core::math::Transcendental> Value<T> {
    /// The [`ValueKind`] of this value.
    pub fn kind(&self) -> ValueKind {
        match self {
            Value::IntHash(_) => ValueKind::Int,
            // A `Char#` payload is its own unlifted type in GHC, but it shares
            // the machine-word KIND: `ValueKind` answers "how is this stored",
            // not "which declared type is it". The declared type is the `Sum`
            // around it (`C# Char#`), which is what distinguishes it.
            Value::CharHash(_) => ValueKind::Int,
            Value::DoubleHash(_) => ValueKind::Double,
            Value::Bytes(_) => ValueKind::Bytes,
            Value::String(_) => ValueKind::String,
            Value::Sum(_, _) => ValueKind::Sum,
            Value::Callable { .. } => ValueKind::Callable,
            Value::Map { .. } => ValueKind::Map,
            Value::Set { .. } => ValueKind::Set,
            Value::Array { .. } => ValueKind::Array,
            Value::Void => ValueKind::Void,
            Value::Buffer(_) => ValueKind::Buffer,
            Value::ThunkCell(_) => ValueKind::Callable,
            Value::Bottom => ValueKind::Bottom,
            Value::Cons(_, _) => ValueKind::Cons,
            Value::Nil => ValueKind::Nil,
            Value::Opaque(_) => ValueKind::Opaque,
            Value::BuiltinCallable { .. } => ValueKind::Callable,
            Value::Retry => ValueKind::Callable,
            Value::Builtin { .. } => ValueKind::Callable,
        }
    }

    /// The `Bool` value for a host boolean: the nullary `Sum` constructor of
    /// the Prelude's `data Bool = False | True`.
    ///
    /// This is the ONE place the compiler's own primitives build a boolean, so
    /// no producer can disagree about the tag assignment. It is a value-level
    /// helper only — nothing in the type system, the arena, the RC walkers or
    /// the renderer knows that `Sum(1, [])` is `True`.
    pub fn bool(b: bool) -> Value<T> {
        Value::Sum(if b { BOOL_TRUE_TAG } else { BOOL_FALSE_TAG }, Vec::new())
    }

    /// The host TEXT this value denotes, when it is a language-side `String`.
    ///
    /// `String` is the synonym `[Char]` (Haskell 2010 §6.1.2), so a string value
    /// is a cons chain of `C# Char#` cells — never a host `String`. This is the
    /// ONE conversion to host text, the mirror of [`Value::text`], and the only
    /// place that knows the chain's shape. Every reader (the I/O boundary, a
    /// fault message, `Show Char`, a test) goes through it, so the
    /// representation can change without any of them learning about it.
    ///
    /// `None` when the value is not a well-formed chain — a phantom character or
    /// a cell that is not `C#`-tagged. A reader must never guess text from a
    /// malformed chain; that would turn a defect into plausible output.
    pub fn text_of(arena: &Arena<Value<T>>, r: crate::arena::ArenaRef) -> Option<String> {
        match arena.get(r)? {
            Value::Nil => Some(String::new()),
            Value::Cons(_, _) => {
                let mut out = String::new();
                let mut cur = Some(r);
                while let Some(c) = cur {
                    let next = match arena.get(c)? {
                        Value::Nil => break,
                        Value::Cons(head, tail) => {
                            match arena.get(*head)? {
                                Value::Sum(0, fields) if !fields.is_empty() => {
                                    match arena.get(fields[0])? {
                                        Value::IntHash(cp) => out.push(
                                            char::from_u32(*cp as u32)
                                                .unwrap_or(char::REPLACEMENT_CHARACTER),
                                        ),
                                        _ => return None,
                                    }
                                }
                                _ => return None,
                            }
                            *tail
                        }
                        _ => return None,
                    };
                    cur = Some(next);
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// The host boolean this value denotes, when it is a `Bool` constructor.
    ///
    /// `None` for every other value — including a `Sum` of another type, which
    /// the caller distinguishes by the constructor tag it expects.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Sum(BOOL_FALSE_TAG, payload) if payload.is_empty() => Some(false),
            Value::Sum(BOOL_TRUE_TAG, payload) if payload.is_empty() => Some(true),
            _ => None,
        }
    }
}

impl<T: rill_core::math::Transcendental> ArenaValue for Value<T> {
    fn visit_refs(&self, mut f: impl FnMut(ArenaRef)) {
        match self {
            Value::Sum(_, fields) => {
                for &x in fields {
                    f(x);
                }
            }
            Value::Callable { env, arg, cell, .. } => {
                f(*env);
                // The suspended application's ARGUMENT is owned by the
                // callable exactly like `env`: `ValueCallInstr::ValueCallLazy`
                // copies it in, and `run_call` reads it when the thunk is
                // forced. Omitting it here left that ref outside the ownership
                // graph, so it was never released — measured: a `do` block
                // leaked six arena slots per run (`live` went 21 → 27 → 33).
                if let Some(a) = arg {
                    f(*a);
                }
                if let Some(c) = cell {
                    f(*c);
                }
            }
            Value::BuiltinCallable { env, cell, .. } => {
                f(*env);
                if let Some(c) = cell {
                    f(*c);
                }
            }
            Value::Map { pairs } => {
                for &(k, v) in pairs {
                    f(k);
                    f(v);
                }
            }
            Value::Set { elems } => {
                for &e in elems {
                    f(e);
                }
            }
            Value::Array { bounds, elems } => {
                f(*bounds);
                for &e in elems {
                    f(e);
                }
            }
            Value::ThunkCell(ThunkState::Forced(r)) => f(*r),
            // Leaves that own no arena children: an `Integer` payload is a
            // `BigInt` (a plain owned integer, not a ref), exactly like `Int`.
            Value::ThunkCell(_) | Value::Bottom | Value::Nil => {}
            Value::Cons(h, t) => {
                f(*h);
                f(*t);
            }
            _ => {}
        }
    }

    fn clone_pooled(&self, pool: &mut BufferPool) -> Result<Self, ArenaError> {
        // Pool-aware clone: read the shape, borrow a payload buffer, copy refs.
        let shape: Option<(u8, usize)> = match self {
            Value::Sum(_, fields) => Some((1, fields.len())),
            Value::Set { elems } => Some((3, elems.len())),
            // The pooled buffer serves the element refs, exactly like the List/Set
            // arm; the bounds ref is copied by value (a plain `ArenaRef`).
            Value::Array { elems, .. } => Some((4, elems.len())),
            _ => None,
        };
        let Some((kind, n)) = shape else {
            return Ok(self.clone());
        };
        if n == 0 {
            return Ok(self.clone());
        }
        let mut buf = pool.take(n).ok_or(ArenaError::CapacityExceeded)?;
        match (kind, self) {
            (1, Value::Sum(c, fields)) => {
                buf.extend_from_slice(fields);
                Ok(Value::Sum(*c, buf))
            }
            (3, Value::Set { elems }) => {
                buf.extend_from_slice(elems);
                Ok(Value::Set { elems: buf })
            }
            (4, Value::Array { bounds, elems }) => {
                buf.extend_from_slice(elems);
                Ok(Value::Array {
                    bounds: *bounds,
                    elems: buf,
                })
            }
            _ => Ok(self.clone()),
        }
    }

    fn detach_payload(&mut self) -> Option<Vec<ArenaRef>> {
        match self {
            Value::Sum(_, fields) => Some(std::mem::take(fields)),
            Value::Set { elems } => Some(std::mem::take(elems)),
            // The pooled payload is EXACTLY the element refs: `bounds` is
            // copied by value, never pooled — symmetric with the shape arm in
            // `clone_pooled` (the `(4, …)` slot), keeping take/put paired.
            Value::Array { elems, .. } => Some(std::mem::take(elems)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_enum_stays_within_its_size_ceiling() {
        // `Integer` is a SUM now, so its payload is an arena ref and the enum's
        // widest variant is unchanged. The ceiling still matters: `Rational` and
        // `Bytes` are boxed for exactly this reason.
        assert!(
            std::mem::size_of::<Value<f32>>() <= 48,
            "Value must not grow: {} bytes",
            std::mem::size_of::<Value<f32>>()
        );
    }

    #[test]
    fn thunk_visits_env_and_cell() {
        let mut a: Arena<Value<f32>> = Arena::with_capacity(16);
        let env = a.alloc(Value::Sum(0, vec![])).unwrap();
        let cell = a.alloc(Value::ThunkCell(ThunkState::Unforced)).unwrap();
        let t = a
            .alloc(Value::Callable {
                fragment: 0,
                env,
                arg: None,
                cell: Some(cell),
            })
            .unwrap();
        a.copy(cell).unwrap(); // extra ref on the cell
        a.drop_ref(t);
        // env freed (only the thunk owned it), cell survives via the extra ref.
        assert_eq!(a.rc(env), 0);
        assert_eq!(a.rc(cell), 1);
    }

    #[test]
    fn thunk_cell_forced_keeps_result_alive() {
        let mut a: Arena<Value<f32>> = Arena::with_capacity(16);
        let res = a.alloc(Value::IntHash(7)).unwrap();
        let cell = a.alloc(Value::ThunkCell(ThunkState::Forced(res))).unwrap();
        a.copy(res).unwrap();
        a.drop_ref(cell);
        assert_eq!(a.rc(res), 1, "forced result survives via the copy");
    }

    #[test]
    fn array_visits_bounds_then_elems() {
        let mut a: Arena<Value<f32>> = Arena::with_capacity(24);
        let lo = a.alloc(Value::IntHash(0)).unwrap();
        let hi = a.alloc(Value::IntHash(2)).unwrap();
        let bounds = a.alloc(Value::Sum(0, vec![lo, hi])).unwrap();
        let e0 = a.alloc(Value::IntHash(10)).unwrap();
        let e1 = a.alloc(Value::IntHash(20)).unwrap();
        let e2 = a.alloc(Value::IntHash(30)).unwrap();
        let arr = a
            .alloc(Value::Array {
                bounds,
                elems: vec![e0, e1, e2],
            })
            .unwrap();

        let mut seen = Vec::new();
        a.get(arr).unwrap().visit_refs(|r| seen.push(r));
        assert_eq!(seen, vec![bounds, e0, e1, e2]);
    }

    #[test]
    fn array_clone_pooled_preserves_shape() {
        let mut a: Arena<Value<f32>> = Arena::with_capacity(24);
        a.pool = BufferPool::new(8, false); // budget one class-0 buffer
        let lo = a.alloc(Value::IntHash(0)).unwrap();
        let hi = a.alloc(Value::IntHash(2)).unwrap();
        let bounds = a.alloc(Value::Sum(0, vec![lo, hi])).unwrap();
        let e0 = a.alloc(Value::IntHash(10)).unwrap();
        let e1 = a.alloc(Value::IntHash(20)).unwrap();
        let e2 = a.alloc(Value::IntHash(30)).unwrap();
        let arr = a
            .alloc(Value::Array {
                bounds,
                elems: vec![e0, e1, e2],
            })
            .unwrap();

        let mut cloned = a.clone_pooled(arr).unwrap();
        match &cloned {
            Value::Array { bounds: b, elems } => {
                assert_eq!(*b, bounds);
                assert_eq!(*elems, vec![e0, e1, e2]);
            }
            other => panic!("expected Array, got {other:?}"),
        }
        // Round-trip the pooled payload: detach must return EXACTLY the three
        // element refs (an `elems.len() + 1`/bounds-in-payload regression
        // yields four refs here and fails immediately). This is the invariant
        // that keeps the pool take/put pair symmetric with `clone_pooled`.
        assert_eq!(cloned.detach_payload(), Some(vec![e0, e1, e2]));
        // The detached payload is the pooled buffer: returning it (what
        // `Arena::drop_ref` does via `put_buf`) keeps the pool reusable.
        a.put_buf(vec![e0, e1, e2]);
        assert!(a.take_buf(3).is_ok(), "pool re-take after put must succeed");
    }

    #[test]
    fn array_detach_payload_reclaims_elems() {
        let mut a: Arena<Value<f32>> = Arena::with_capacity(24);
        let lo = a.alloc(Value::IntHash(0)).unwrap();
        let hi = a.alloc(Value::IntHash(2)).unwrap();
        let bounds = a.alloc(Value::Sum(0, vec![lo, hi])).unwrap();
        let e0 = a.alloc(Value::IntHash(10)).unwrap();
        let e1 = a.alloc(Value::IntHash(20)).unwrap();
        let e2 = a.alloc(Value::IntHash(30)).unwrap();
        let arr = a
            .alloc(Value::Array {
                bounds,
                elems: vec![e0, e1, e2],
            })
            .unwrap();

        let payload = a.get_mut(arr).unwrap().detach_payload();
        assert_eq!(payload, Some(vec![e0, e1, e2]));
    }
}
