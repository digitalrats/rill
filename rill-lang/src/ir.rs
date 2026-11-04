//! Flat, register-machine intermediate representation.
//!
//! The IR computes the program's single output sample from its input sample(s)
//! using a scratch register file (`Vec<f64>`, cleared per sample) plus a
//! persistent state vector for feedback, `@` delays, and built-in calls.
//! Instructions are in evaluation order; each writes exactly one register (SSA-like).
//!
//! The interpreter executes this per sample. The future Cranelift backend
//! consumes the same structure.

use crate::builtin::BuiltinKind;
use num_bigint::BigInt;
use num_rational::BigRational;

/// A register index into the per-sample scratch file.
pub type Reg = usize;

/// A register index into the value-register scratch file (cleared at the end
/// of each run).
pub type ValueReg = usize;

/// A slot index into the persistent state vector.
pub type StateSlot = usize;

/// A unique identifier for a probe point in the IR.
#[cfg(feature = "debug")]
pub type ProbeId = u32;

/// A single unary math primitive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp {
    /// negate
    Neg,
    /// absolute value
    Abs,
    /// sine
    Sin,
    /// cosine
    Cos,
    /// tangent
    Tan,
    /// square root
    Sqrt,
    /// e^x
    Exp,
    /// natural log
    Ln,
    /// hyperbolic tangent
    Tanh,
}

/// A single binary math primitive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinArith {
    /// +
    Add,
    /// -
    Sub,
    /// *
    Mul,
    /// /
    Div,
    /// %
    Rem,
    /// min
    Min,
    /// max
    Max,
    /// atan2 (four-quadrant arctangent, elementwise)
    Atan2,
}

/// A value-track collection operation dispatched by the interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueBuiltinOp {
    /// Prepend an element to a list.
    Cons,
    /// Build a lazy cons cell (`Value::Cons`): the tail is NOT forced — this
    /// is the constructor behind `:` in complete mode and enables infinite
    /// sequences.
    LazyCons,
    /// The empty lazy list (`Value::Nil`).
    Nil,
    /// Read the first element of a list (a `Maybe`).
    Head,
    /// Drop the first element of a list.
    Tail,
    /// Count the elements of a list/set/map (an immutable array reports its
    /// flat element count — see `arrayElems`).
    Length,
    /// Map a function over a list.
    Map,
    /// Left-fold a function over a list.
    Fold,
    /// Keep the elements of a list satisfying a predicate.
    Filter,
    /// Allocate an empty list with a capacity.
    ListEmpty,
    /// Insert a (key, value) pair into a map.
    InsertMap,
    /// Look up a key in a map (a `Maybe`).
    Lookup,
    /// Test whether an element belongs to a map/set.
    Member,
    /// Insert an element into a set.
    InsertSet,
    /// Allocate an empty map with a capacity.
    MapEmpty,
    /// Allocate an empty set with a capacity.
    SetEmpty,
    /// Bind (concat-map) a function over a list, splicing the results
    /// (`bind xs f` for the `Monad List` instance).
    ConcatMap,
    /// Concatenate two lists (`Monoid List.mappend`).
    AppendList,
    /// Concatenate two strings (`Monoid String.mappend`).
    ConcatString,
    /// Render a Double as a String (`show_double`).
    ShowDouble,
    /// Render an Int as a String (`show_int`).
    ShowInt,
    /// Render an `Integer` as a String (`show_integer`): the exact decimal
    /// expansion of the arbitrary-precision value.
    ShowInteger,
    /// Render a Bool as a String (`show_bool`): `True` → `"True"`,
    /// `False` → `"False"` (the Haskell constructor spelling).
    ShowBool,
    // ---- Immutable array storage (flat, type-agnostic primitives) ----
    // Every index computation lives in the language (`Ix`); the interpreter
    // only ever sees a stored `Pair i i`, flat element lists and flat offsets.
    /// Build an immutable array from its bounds and flat element list:
    /// `arrayFromList bounds elems`.
    ArrayFromList,
    /// Read the stored bounds (`Pair i i`) back out: `arrayBounds arr`.
    ArrayBounds,
    /// Read the flat elements back out as a `List e`: `arrayElems arr`.
    ArrayElems,
    /// Read the element at a FLAT offset (bounds-checked; an out-of-range
    /// offset latches a clean runtime fault): `arrayIndexFlat arr i`.
    ArrayIndexFlat,
    /// Return a NEW array with the given flat `(offset, value)` pairs applied:
    /// `arrayUpdate arr assocs`. The source array is never mutated.
    ArrayUpdate,
    /// Return a NEW array with a binary accumulator applied to the given flat
    /// `(offset, value)` pairs: `arrayAccum arr f assocs`.
    ArrayAccum,
    /// Copy a signal buffer into an immutable array of `Int`-indexed `Double`s
    /// (`lo = 0`, `hi = len - 1`): `arrayFromBuffer buf`.
    ArrayFromBuffer,
    /// Copy an immutable `Int`-indexed `Double` array into a signal buffer:
    /// `bufferFromArray arr`.
    BufferFromArray,
    /// Fill a whole signal block with one scalar: `bufferFromDouble x`.
    ///
    /// This is the EXPLICIT constructor for `Double → FixedBuffer Double`. A
    /// buffer is an ordinary value (no special path, no operator coercion), so a
    /// `Double` argument must not flow into a buffer parameter by itself —
    /// exactly like `Ratio`'s `:%` or `bufferFromArray`. Sibling of
    /// `bufferFromArray`; the runtime behaviour is the whole-buffer constant
    /// `ValueBufferConst` already performs.
    BufferFromDouble,
    /// The inclusive `Int` range of a bounds pair: `listRange (l, u)` →
    /// `[l, l+1, …, u]` (the empty list when `u < l`). The single
    /// list-GENERATING primitive — the language has no recursion in strict mode
    /// and no `enumFromTo`, so `Ix.range` needs it to build its result. It takes
    /// a `Pair Int Int`, so it is Int-only by construction.
    ListRange,
    /// `arrayFromList` with the STRICT length check behind the language-level
    /// `listArray`: `arrayFromListChecked bounds rangeSize elems`. A mismatch
    /// between the element count and `rangeSize` (computed by the language from
    /// the `Ix` instance) latches a clean fault instead of building a
    /// mis-indexed array.
    ArrayFromListChecked,
    /// Build an immutable array from its bounds and an index-typed
    /// `List (Pair i e)` of associations: every unlisted position becomes one
    /// shared lazy hole whose force latches a clean fault (Task 2 lands the
    /// hole mechanism; the arm latches `not implemented yet` until then).
    ArrayFromAssocs,
    /// Build an immutable array whose every position is the given seed value:
    /// `arraySeed bounds init`.
    ArraySeed,
    /// Greatest common divisor of two `Integer`s (`gcd`, Haskell 2010 Prelude
    /// §6.4.2): binary GCD on the operands' magnitudes, so the result is
    /// non-negative (`gcd (-4) 6` is `2`) and exact at any width.
    ///
    /// The signature is `Integer -> Integer -> Integer`, NOT
    /// `Integral a => a -> a -> a`: rill has no `Integral` class (design A6 /
    /// OD-24), so the kernel is honestly narrower than the Report's.
    Gcd,
    /// `Data.Ratio`'s smart constructor `(%)`: build a `Ratio Integer` from a
    /// numerator and a denominator, in LOWEST TERMS with the sign on the
    /// numerator, faulting on a zero denominator (H2010's `%` is partial). One
    /// normalisation site, used by `%` itself and by every `Ratio` arithmetic
    /// body.
    RatioPercent,
}

/// A value-track effect operation (the ST/region and IO-stream primitives).
///
/// The ST operations are first-class: lowered to
/// [`Value::BuiltinCallable`](crate::arena::Value::BuiltinCallable), captured
/// with their arguments and applied to the region's STState token by the
/// enclosing `ST` record's `unST` closure. `RunST`/`RunSTArray` are emitted
/// directly as a [`ValueInstr::ValueEffectOp`] — they consume an `ST` value and
/// run its region, the latter freezing the region's `STArray` result.
///
/// The IO-stream operations use the same shape: lowered to a `BuiltinCallable`
/// and applied to the `World` token by the enclosing `IO` record's `unIO`
/// closure. They read and mutate the program's
/// [`WorldState`](crate::program::WorldState), which is the runtime
/// realization of `realWorld`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueEffectOp {
    /// `runST st`: enter a fresh, isolated region; apply the `ST` value's
    /// `unST` closure to a fresh STState token, discard the final state, and
    /// release every cell the region allocated.
    RunST,
    /// `newSTRef v`: allocate a cell holding `v` in the current region.
    NewStRef,
    /// `readSTRef r`: read the current cell value.
    ReadStRef,
    /// `writeSTRef r v`: overwrite the cell value.
    WriteStRef,
    /// `modifySTRef r f`: overwrite the cell value with `f` applied to it.
    ModifyStRef,
    /// `newArrayFlat bounds n init`: allocate a mutable array cell in the
    /// current region. `bounds` is the stored `Pair i i` value, `n` the flat
    /// element count (the language computes it via `rangeSize`), and `init`
    /// the initial value of every element.
    NewArrayFlat,
    /// `readArrayFlat a i`: read the element at the flat offset `i`.
    ReadArrayFlat,
    /// `writeArrayFlat a i v`: overwrite the element at the flat offset `i`.
    WriteArrayFlat,
    /// `modifyArrayFlat a i f`: overwrite the element at the flat offset `i`
    /// with `f` applied to its current value.
    ModifyArrayFlat,
    /// `getBounds a`: read the cell's stored bounds back out as a `Pair i i`.
    GetArrayBounds,
    /// `getElems a`: read the cell's current elements back out as a `List e`.
    GetArrayElems,
    /// `newArrayFromListFlat bounds n xs`: allocate a mutable array cell in
    /// the current region and seed its elements from `xs` (the strict
    /// `newListArray` counterpart of [`Self::NewArrayFlat`]). `n` is the
    /// language-computed `rangeSize`; a list whose length differs latches a
    /// clean fault.
    NewArrayFromListFlat,
    /// `runSTArray st`: like [`Self::RunST`], but FREEZE the region's
    /// `STArray` result into an immutable `Array` (a refcount transfer — no
    /// element copies).
    RunSTArray,
    /// `fromList xs`: allocate a memory input stream over `xs` in the World's
    /// stream table and yield its opaque handle.
    StreamFromList,
    /// `toList s`: drain a memory input stream into a `List`.
    StreamToList,
    /// `write mb out`: push `Just a` into an output stream (`Nothing` closes
    /// it); the stdio targets append to the World's captured console.
    StreamWrite,
    /// `read s`: pull the next element of an input stream; `Nothing` at EOF.
    StreamRead,
    /// `atEnd s`: report whether an input stream is at EOF, without consuming
    /// the pending element.
    StreamAtEnd,
    /// `unread x s`: push `x` back onto an input stream; the next `read`
    /// returns it.
    StreamUnread,
    /// `connect input output`: pull from `input` into `output` until input EOF,
    /// then close `output` (`write Nothing`).
    StreamConnect,
    /// `makeInputStream act`: wrap the program's `IO (Maybe a)` action as a
    /// memory input stream; each `read` runs the action.
    StreamMakeInput,
    /// `makeOutputStream sink`: wrap the program's `Maybe a -> IO ()` handler
    /// as a memory output stream; each `write` applies the handler.
    StreamMakeOutput,
}

/// Value-track comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    /// Equal to.
    Eq,
    /// Not equal to.
    Ne,
    /// Less than.
    Lt,
    /// Greater than.
    Gt,
    /// Less than or equal to.
    Le,
    /// Greater than or equal to.
    Ge,
}

/// The numeric TRACK a [`ValueInstr::ValueFromInteger`] /
/// [`ValueInstr::ValueFromRational`] conversion builds its result on.
///
/// `fromInteger`'s instance decides the type, and an unbound `dst` register
/// cannot, so the target travels with the instruction.
///
/// **`Int` IS a variant**, and it exists precisely because Haskell 2010's
/// `fromInteger :: Integer -> Int` is a TRUNCATION: `123456789012345678901234567890
/// :: Int` must keep GHC's low-64-bit answer, which is only reachable by
/// converting the literal's EXACT `Integer` payload at the instance. That makes
/// [`literal_to_i64`](crate::lower::literal_to_i64) the ONE truncation boundary
/// and this instruction its single execution site, instead of the old
/// per-position guess that truncated before it knew the target.
///
/// **There is no `Ratio` variant**, for the "one representation" reason:
/// `Ratio`'s `fromInteger` is a SOURCE equation (`fromInteger n = Ratio { num:
/// n, den: 1 }`), so a `Ratio` target is built from ordinary record
/// construction, never from this instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueTyTag {
    /// `Int`: the Haskell 2010 `fromInteger` truncation to 64 bits.
    Int,
    /// `Integer`: arbitrary precision, exact — never through `f64`.
    Integer,
    /// `Double`: correctly rounded (`Int as f64`, or the correctly rounded
    /// decimal parse of an `Integer`).
    Double,
    /// A buffer type (`FixedBuffer elem`): the whole block filled with the
    /// value, i.e. the `Num (FixedBuffer e)` instance's `fromInteger`.
    Buffer,
}

/// A straight-line run of value instructions ending in a terminator.
#[derive(Debug, Clone, PartialEq)]
pub struct ValueBlock {
    /// Instructions executed in order.
    pub instrs: Vec<ValueInstr>,
    /// How the block ends.
    pub term: ValueTerm,
}

impl Default for ValueBlock {
    fn default() -> Self {
        ValueBlock {
            instrs: Vec::new(),
            term: ValueTerm::Halt,
        }
    }
}

/// The data-driven successor(s) of a value block. Control flow lives in these
/// ids (data), not in the Rust call stack.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueTerm {
    /// Run the block with the given id.
    Fallthrough(usize),
    /// Branch on a sum value's constructor tag.
    ///
    /// This is the ONLY conditional terminator: a boolean condition is an
    /// ordinary `Bool` sum value (`data Bool = False | True`), so `if`, a guard,
    /// and a `case` arm all test a constructor tag on the same term.
    BranchCtor {
        /// Value register holding the scrutinee sum.
        slot: usize,
        /// Constructor tag that selects the `then` block.
        ctor: u32,
        /// Block to run when the scrutinee's ctor matches.
        then: usize,
        /// Block to run otherwise.
        els: usize,
    },
    /// End of the value track (or fragment).
    Halt,
}

/// The Prelude-internal spelling of the value-track fault instruction
/// ([`ValueInstr::ValueFault`]).
///
/// `error` (Haskell 2010 Prelude §9.1) is an ordinary, SHADOWABLE binding: a
/// user program may define its own `error`, and a λ-parameter named `error` is
/// a captured value. The language's OWN partial operations therefore cannot
/// spell their bottom with it — `Ratio`'s zero-denominator fault would be
/// hijacked by a user `error x = Ratio { num: 7, den: 1 }`, and `recip (0/1)`
/// would answer `7/1` instead of faulting.
///
/// `__fault` is a single RESERVED SPELLING compared literally in two places
/// (`infer` and `lower`), not a syntactic convention: the lexer has no `__`
/// prefix rule, so a user binding of this exact name is shadowed by the
/// internal arm at every site except where a definition-site arm runs first.
/// The spelling is internal to the PRELUDE and is not part of the language's
/// surface.
pub const VALUE_FAULT_PRIMITIVE: &str = "__fault";

/// The Prelude-internal spelling of the ratio normalisation kernel
/// ([`ValueBuiltinOp::RatioPercent`]).
///
/// `(%)` is `Data.Ratio`'s surface constructor and, like every H2010 Prelude
/// binding, it is SHADOWABLE — a program may define `(%) a b = …`. The
/// `Ratio` instance bodies are inlined BY NAME, so if they spelled their
/// normalisation `%` a program's own `%` would answer `a / b`, and the
/// language's arithmetic would silently become the program's function. That is
/// exactly the defect [`VALUE_FAULT_PRIMITIVE`] exists to prevent.
///
/// `__ratio_percent` is therefore a single RESERVED SPELLING compared
/// literally in both `infer` and `lower`, ahead of every definition-site arm —
/// the same technique as `__fault`, and for the same reason. It is internal to
/// the PRELUDE and is not part of the language's surface.
pub const RATIO_PERCENT_PRIMITIVE: &str = "__ratio_percent";

/// The Prelude-internal spelling of the integer gcd kernel
/// ([`ValueBuiltinOp::Gcd`]).
///
/// `gcd` is an ordinary, SHADOWABLE Haskell 2010 Prelude binding (Report
/// §6.4.2), so the public `gcd` is a PRELUDE DEFINITION (`gcd a b = __gcd a
/// b`) that a program may replace. The kernel underneath it is spelled
/// `__gcd` and resolved by RESERVED SPELLING, the same technique as
/// [`VALUE_FAULT_PRIMITIVE`] — a spelling a program cannot intercept, so
/// nothing the language itself does can be reached through a redefinable name.
/// It is internal to the PRELUDE and is not part of the language's surface.
pub const GCD_PRIMITIVE: &str = "__gcd";

/// The literal-constructor choice (`__integer_tag n`): 0 when `n` fits `Int#`
/// (so a literal would be `IS`), 1 when it is positive and too large (`IP`),
/// 2 when it is negative and too small (`IN`).
///
/// Measured against GHC 9.10.3 (design 2026-11-02 §1.2): the boundary is
/// exactly `i64`'s range — `-2^63` (whose magnitude needs 64 bits) is still
/// `IS` — so the predicate is "fits `i64`", not "magnitude below 64 bits".
pub const INTEGER_TAG_PRIMITIVE: &str = "__integer_tag";

/// The `ByteArray#` length a value's magnitude occupies
/// (`__integer_magnitude_bytes n`): `ceil(bits / 64) * 8`, the whole-limb count
/// GHC's `IP`/`IN` carry (measured: `2^63` -> 8, `2^64` -> 16, `2^128` -> 24).
///
/// Minimal big-endian bytes would answer 9 and 17, so this is the ONE place the
/// padding rule lives (design 2026-11-02 §2.6).
pub const INTEGER_MAGNITUDE_BYTES_PRIMITIVE: &str = "__integer_magnitude_bytes";

/// The four primitive conversions (design 2026-11-02 §2.3). Each is an EXPLICIT
/// conversion: no program text can build or read an opaque primitive, so the
/// only way in or out is one of these named functions.
/// `Int` -> `Int#`: the only way into the opaque primitive. The runtime
/// representation is shared with `Int` (GHC's `Int = I# Int#`), so the
/// conversion moves one machine word and invents no second representation.
pub const UNBOX_INT_PRIMITIVE: &str = "__unbox_int";
/// `Int#` -> `Int`: the only way out of the opaque primitive.
pub const BOX_INT_PRIMITIVE: &str = "__box_int";
/// `Double` -> `Double#`: the only way into the opaque primitive.
pub const UNBOX_DOUBLE_PRIMITIVE: &str = "__unbox_double";
/// `Double#` -> `Double`: the only way out of the opaque primitive.
pub const BOX_DOUBLE_PRIMITIVE: &str = "__box_double";

/// The magnitude as a real byte container (`__integer_to_bytes`): big-endian,
/// zero-padded to whole 8-byte limbs, which is the `ByteArray#` payload's shape.
///
/// Its MATHEMATICS is `BigInt`'s — the bytes are only ever decoded back into one
/// — so the two representations of a magnitude cannot drift apart.
pub const INTEGER_TO_BYTES_PRIMITIVE: &str = "__integer_to_bytes";
/// The inverse (`__integer_from_bytes`): bytes back to the EXACT value.
pub const INTEGER_FROM_BYTES_PRIMITIVE: &str = "__integer_from_bytes";

/// A value instruction. Runs in the value-track phase of the program's single
/// execution (the entry fragment body), operating on value registers and the
/// fixed arena.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueInstr {
    /// Push a scope frame onto the runtime cell stack.
    ValuePushScope,
    /// Pop a scope frame, releasing cell refs.
    ValuePopScope,
    /// Bind a cell (fresh slot) for a local variable.
    ValueBindCell {
        /// Destination value register (holds the cell ref).
        dst: usize,
    },
    /// Read a variable: copy the value out of the cell into a fresh slot
    /// (the result is a new owner, it does not share the cell's value).
    ///
    /// Inside a function fragment, `cell` is a CAPTURE index: a free variable
    /// of the lambda, read from the call's temporary env frame (see
    /// [`run_call`](crate::backend::interp::run_call)) when
    /// `cell < active_fragment_cells.len()`. Outside a fragment, `cell` is a
    /// value register holding a cell ref.
    ValueReadCell {
        /// Destination value register.
        dst: usize,
        /// Value register holding the cell ref, or the fragment capture index.
        cell: usize,
    },
    /// Write a variable: value ref into a cell.
    ValueWriteCell {
        /// Cell register to write into.
        cell: usize,
        /// Value register to write.
        src: usize,
    },
    /// Create an Int value.
    ValueConstInt {
        /// Destination value register.
        dst: usize,
        /// The value.
        value: i64,
    },
    /// Create an `Integer` value (Haskell 2010 arbitrary-precision integer).
    ValueConstInteger {
        /// Destination value register.
        dst: usize,
        /// The value. Boxed: an `Integer` payload is wider than a register.
        value: Box<BigInt>,
    },
    /// Which literal constructor an `Integer`'s magnitude maps to: 0 = fits
    /// `Int#` (would be `IS`), 1 = positive beyond it (`IP`), 2 = negative
    /// beyond it (`IN`).
    ///
    /// A kernel result, not a constructor: the choice is a function of the
    /// VALUE, so it has no type variable and consults no instance. It is how
    /// step 1 pins the boundary before any constructor exists.
    ValueIntegerTag {
        /// Destination value register.
        dst: usize,
        /// The `Integer` register whose magnitude is classified.
        src: usize,
    },
    /// The `ByteArray#` length an `Integer`'s magnitude occupies: whole 8-byte
    /// limbs (`ceil(bits / 64) * 8`).
    ValueIntegerMagnitudeBytes {
        /// Destination value register.
        dst: usize,
        /// The `Integer` register whose magnitude is measured.
        src: usize,
    },
    /// A primitive box/unbox conversion: the value is unchanged, only its
    /// STATIC type moves between the boxed leaf and the opaque primitive.
    ///
    /// The runtime representation is shared deliberately — `Int#` and `Int` hold
    /// the same machine word, exactly as GHC's `Int` is `I# Int#` — so no second
    /// representation exists for the two forms to drift apart.
    ValuePrimitiveConvert {
        /// Destination value register.
        dst: usize,
        /// The operand register.
        src: usize,
    },
    /// `Integer` -> its magnitude as a real byte container.
    ValueIntegerToBytes {
        /// Destination value register.
        dst: usize,
        /// The `Integer` register whose magnitude is encoded.
        src: usize,
    },
    /// A byte container -> the `Integer` it encodes.
    ValueIntegerFromBytes {
        /// Destination value register.
        dst: usize,
        /// The `ByteArray#` register decoded.
        src: usize,
    },
    /// Compare two `Integer` sums NUMERICALLY.
    ///
    /// The structural `ValueCompare` cannot do this: its `Sum` arm orders by
    /// constructor TAG first (`IS`=0, `IP`=1, `IN`=2), which says
    /// `-2^63-1 > 2^63`. GHC hand-writes `instance Ord Integer` for the same
    /// reason. Both operands are decoded through `integer_of`, the ONE bridge
    /// from the representation to a `BigInt`.
    ValueCompareBigInt {
        /// Destination value register (a `Bool` sum).
        dst: usize,
        /// The comparison.
        op: CmpOp,
        /// Left operand: an `Integer` sum.
        a: usize,
        /// Right operand: an `Integer` sum.
        b: usize,
    },
    /// A `ByteArray#` constant — the magnitude bytes of `IP`/`IN`.
    ValueConstBytes {
        /// Destination value register.
        dst: usize,
        /// The magnitude, big-endian over whole 8-byte words.
        value: Vec<u8>,
    },
    /// Create a `Double` value.
    ValueConstDouble {
        /// Destination value register.
        dst: usize,
        /// The value.
        value: f64,
    },
    /// Create an exact `Rational` value — the payload Haskell 2010 §6.4.1's
    /// fractional literal denotes (Task 6 keeps it exact from the source
    /// digits, never via `f64`). `fromRational` converts it at the instance.
    ///
    /// Boxed: a `BigRational` payload is wider than a register.
    ValueConstRational {
        /// Destination value register.
        dst: usize,
        /// The value.
        value: Box<BigRational>,
    },
    /// Element-wise arithmetic on two value channels: reads the numeric
    /// payloads of the value registers `a` and `b` and allocates the result into
    /// `dst`. The kernel preserves the operands' numeric TRACK: an `Int` pair
    /// computes in `i64` (wrapping) and yields an `Int`, an `Integer` pair
    /// computes exactly and yields an `Integer`, and a `Double` operand computes
    /// in `f64` and yields a `Double`. Lowering makes both operands the same
    /// kind (the solved instance fixes the `Num a` variable), so a mixed pair is
    /// a lowering bug. Unbound operands are a fault, not `0.0`.
    ValueAdd {
        /// Destination value register (the result, on the operands' track).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// See [`ValueInstr::ValueAdd`].
    ValueSub {
        /// Destination value register (the result, on the operands' track).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// See [`ValueInstr::ValueAdd`].
    ValueMul {
        /// Destination value register (the result, on the operands' track).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// `quot a b`: integer division truncated TOWARD ZERO (Report §6.4.2).
    ///
    /// A separate instruction from `ValueDiv` because they are different
    /// operations on different class methods: `(/)` is `Fractional` and float
    /// division, `quot` is `Integral` and integer division. Measured GHC:
    /// `(-7) quot 2 = -3`, `(-7) div 2 = -4`.
    ValueQuot {
        /// Destination value register.
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// `rem a b`: the remainder of `quot`, carrying the DIVIDEND's sign.
    ValueRem {
        /// Destination value register.
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// `div a b`: integer division truncated toward NEGATIVE INFINITY.
    ValueIntDiv {
        /// Destination value register.
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// `mod a b`: the remainder of `div`, carrying the DIVISOR's sign.
    ValueMod {
        /// Destination value register.
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// See [`ValueInstr::ValueAdd`].
    ValueDiv {
        /// Destination value register (a `Double`: division is float division).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// `negate x`: the additive inverse, on the operand's own numeric track.
    ///
    /// Dispatches on the OPERAND, never on the method name (the shape `+`
    /// already has): an `Int` computes `0i64.wrapping_sub(x)` and yields an
    /// `Int`, an `Integer` computes exactly and yields an `Integer`, a `Double`
    /// negates and yields a `Double`, and a `Buffer` negates the whole block
    /// element-wise through the `UnOp::Neg` slice path.
    ///
    /// A `Ratio` never reaches here: its `negate` is a source equation
    /// (Haskell 2010's `negate (x :% y) = (-x) :% y`).
    ValueNegate {
        /// Destination value register (the result, on the operand's track).
        dst: usize,
        /// Operand value register.
        src: usize,
    },
    /// `abs x`: the magnitude, on the operand's own numeric track.
    ///
    /// Dispatches on the OPERAND: `Int` wraps (`abs i64::MIN` stays
    /// `i64::MIN`, which is what GHC 9.10.3 prints), `Integer` stays exact,
    /// `Double` is `f64::abs`, and a `Buffer` runs the SAME
    /// `abs_slice::<T, 4, ScalarVector4<T>>` the by-name branch used — the
    /// function is a `ScalarVector4` loop, so routing it from this instruction
    /// is byte-identical to routing it from lowering's buffer branch.
    ValueAbs {
        /// Destination value register (the result, on the operand's track).
        dst: usize,
        /// Operand value register.
        src: usize,
    },
    /// `signum x`: `-1`, `0` or `1` of the operand's OWN type (Haskell 2010
    /// §6.4.4).
    ///
    /// Dispatches on the OPERAND: `Int` yields an `Int`, `Integer` an exact
    /// `Integer` (no `f64` round-trip — a bignum would lose every digit past
    /// 2^53), `Double` an `f64` (so `signum (-0.0) = -0.0` and `signum NaN =
    /// NaN`, exactly as GHC prints them), and a `Buffer` the element-wise
    /// result over the block.
    ValueSignum {
        /// Destination value register (the result, on the operand's track).
        dst: usize,
        /// Operand value register.
        src: usize,
    },
    /// `recip x`: `1 / x`, always on the `Double` track.
    ///
    /// `Fractional` has no `Int`/`Integer` instance (Haskell 2010 §6.4.4), so
    /// every reachable operand is a `Double` or a `Buffer`; an `Int` or
    /// `Integer` operand is a lowering bug and latches a fault rather than
    /// silently truncating `1/x`.
    ValueRecip {
        /// Destination value register (a `Double`, or a `Buffer`).
        dst: usize,
        /// Operand value register.
        src: usize,
    },
    /// `compare a b`: the three-way order as an `Int` (`-1`/`0`/`1`).
    ///
    /// The order is [`value_cmp_ref`](crate::backend::interp::value_cmp_ref) —
    /// the SAME structural total order `==`/`<` and the `Map`/`Set` binary
    /// search use, so `compare a b < 0` can never disagree with `a < b`. A
    /// `Double` therefore sorts NaN greatest and treats NaN as equal to NaN
    /// (a genuine total order), and two values of different kinds compare by
    /// `kind_rank`.
    ///
    /// **Recorded divergence (A8):** Haskell 2010 returns `Ordering`; rill has
    /// no `Ordering` type yet, so `Ord.compare :: a -> a -> Int`.
    ValueCompare3 {
        /// Destination value register (an `Int`).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// `fromInteger n`: widen `n` to the instance's type — Haskell 2010
    /// §6.4.1's `fromInteger :: Integer -> a`.
    ///
    /// `target` is REQUIRED: the instance decides the type and an unbound `dst`
    /// register cannot (see [`ValueTyTag`]). The instruction accepts an `Int`
    /// OR an `Integer` payload for the source, because the Prelude currently
    /// declares `fromInteger : Int -> a`; Task 7 re-pins the signature at
    /// `Integer` and the `Int` arm becomes unreachable rather than removed, so
    /// both declaration generations are served by one instruction.
    ValueFromInteger {
        /// Destination value register.
        dst: usize,
        /// The source value register (an `Int` or an `Integer`).
        src: usize,
        /// The numeric track to build.
        target: ValueTyTag,
    },
    /// `fromRational r`: convert an exact `Rational` to the instance's type —
    /// Haskell 2010 §6.4.1's `fromRational :: Rational -> a`, the companion of
    /// [`ValueInstr::ValueFromInteger`] and the operator every FRACTIONAL
    /// literal denotes.
    ///
    /// `target` is required for the same reason: the instance decides the type
    /// and an unbound `dst` register cannot (see [`ValueTyTag`]). The source is
    /// an exact [`BigRational`] leaf, so a `Double` target performs the ONE
    /// correctly-rounded conversion the lexer's exact payload deserves.
    ValueFromRational {
        /// Destination value register.
        dst: usize,
        /// The source value register (an exact `Rational`).
        src: usize,
        /// The numeric track to build.
        target: ValueTyTag,
    },
    /// Construct a record: alloc + write field refs.
    ValueConstructRecord {
        /// Destination value register.
        dst: usize,
        /// Field value registers (refs).
        fields: Vec<usize>,
    },
    /// Construct a sum: alloc + write constructor + payload.
    ValueConstructSum {
        /// Destination value register.
        dst: usize,
        /// Constructor index.
        ctor: u32,
        /// Payload value registers.
        payload: Vec<usize>,
    },
    /// Project a field: read `field` of the record in `slot`.
    ValueProject {
        /// Destination value register.
        dst: usize,
        /// Record value register.
        slot: usize,
        /// Field index.
        field: usize,
    },
    /// COW-mutate a field of a record.
    ValueUpdateField {
        /// Record value register (in/out: may be COW-copied).
        slot: usize,
        /// Field index.
        field: usize,
        /// New field value register.
        src: usize,
    },
    /// Wrap a value in a newtype.
    ValueNewtype {
        /// Destination value register.
        dst: usize,
        /// Inner value register.
        src: usize,
    },
    /// Unwrap a newtype to its inner value.
    ValueUnwrap {
        /// Destination value register.
        dst: usize,
        /// Newtype value register.
        src: usize,
    },
    /// Call a first-class function value at runtime: dispatches to the
    /// [`FragmentIr`] referenced by the callable's `fragment` id, binding the
    /// caller's argument registers and copying the fragment's result into `dst`.
    ValueCallFunc {
        /// Destination value register.
        dst: usize,
        /// Value register holding the [`Value::Callable`] to call.
        closure_slot: usize,
        /// Argument value registers (passed by value into the fragment).
        args: Vec<usize>,
    },
    /// Lazily apply a first-class function value (complete mode): builds a lazy
    /// [`Value::Callable`] (a thunk) over the callable's fragment and an env
    /// record that concatenates the callable's captured env with the argument
    /// refs. The application does NOT run — it suspends as a thunk and runs on
    /// demand.
    ValueCallLazy {
        /// Destination value register (the thunk).
        dst: usize,
        /// Value register holding the [`Value::Callable`] to apply.
        closure_slot: usize,
        /// Argument value registers (captured into the thunk's env, unforced).
        args: Vec<usize>,
    },
    /// Construct a first-class function value: allocates an eager
    /// [`Value::Callable`] (no memo cell) referencing an [`Ir::fragments`] body
    /// and the env record in `env`. Emitted when a function definition
    /// reference or lambda literal appears in value position.
    ValueMakeClosure {
        /// Destination value register.
        dst: usize,
        /// Value register holding the captured environment record ref (a
        /// dummy `Void` slot when nothing is captured).
        env: usize,
        /// Index into [`Ir::fragments`].
        fragment: usize,
    },
    /// Share a value (RC++).
    ValueCopy {
        /// Destination value register (same slot).
        dst: usize,
        /// Source value register.
        src: usize,
    },
    /// Drop a value (RC--, free at 0).
    ValueDrop {
        /// Value register to drop.
        src: usize,
    },
    /// Read a per-tick value-state slot (for `~` / `@` on values).
    ValueStateRead {
        /// Destination value register.
        dst: usize,
        /// State slot.
        slot: usize,
    },
    /// Write a per-tick value-state slot.
    ValueStateWrite {
        /// State slot.
        slot: usize,
        /// Value register.
        src: usize,
    },
    /// Dispatch on a sum constructor: yields the payload refs for the matched arm.
    ValueMatch {
        /// Destination value registers for the selected arm's payload.
        dst: Vec<usize>,
        /// Scrutinee sum value register.
        slot: usize,
        /// Constructor index to match.
        ctor: u32,
    },
    /// Read a named parameter slot as a Double value.
    ///
    /// The IR index selects a NAME in [`Ir::params`]; the run-time store is the
    /// world's name-addressed [`rill_core::Params`]. `"sample_rate"` reads
    /// [`Params::sample_rate`](rill_core::Params::sample_rate) (the field), so
    /// `?sample_rate` never lives in the named map.
    ValueReadParam {
        /// Destination value register.
        dst: usize,
        /// Index into [`Ir::params`].
        idx: usize,
    },
    /// Read the world's sample rate as a Double value.
    ///
    /// Executes to `Value::Double(world.params.sample_rate as f64)`. The
    /// `smooth` operator uses it to compute its one-pole coefficient at run
    /// time (the compiler never sees a sample rate); user-level `?sample_rate`
    /// resolves to the same field through [`ValueInstr::ValueReadParam`].
    ValueReadSampleRate {
        /// Destination value register.
        dst: usize,
    },
    /// The unit value `()` (`Value::Void`).
    ValueConstVoid {
        /// Destination value register.
        dst: usize,
    },
    /// An opaque runtime handle constant (the stdio stream handles). Programs
    /// cannot construct opaque values themselves; only runtime-provided
    /// constants such as `stdout`/`stderr` lower to this instruction.
    ValueConstOpaque {
        /// Destination value register.
        dst: usize,
        /// The handle payload.
        handle: u32,
    },
    /// String literal.
    ValueConstString {
        /// Destination value register.
        dst: usize,
        /// The value.
        value: String,
    },
    /// List literal: alloc the container + element refs.
    ValueListLit {
        /// Destination value register.
        dst: usize,
        /// Element value registers (refs).
        elems: Vec<usize>,
    },
    /// Map literal with string keys.
    ValueMapLit {
        /// Destination value register.
        dst: usize,
        /// Key value registers (refs).
        keys: Vec<usize>,
        /// Value value registers (refs).
        vals: Vec<usize>,
    },
    /// Value-track comparison.
    ValueCompare {
        /// Destination value register.
        dst: usize,
        /// Comparison operator.
        op: CmpOp,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
    },
    /// Value-track boolean negation: `not b`.
    ValueNot {
        /// Destination value register.
        dst: usize,
        /// Boolean operand value register.
        src: usize,
    },
    /// Latch a `ProcessError::Processing` for this run (runtime match
    /// non-exhaustive). The run fails when the latch is consumed by the
    /// entry-fragment runner.
    ValueSetError,
    /// `error msg` — Haskell 2010 Prelude §9.1's `error :: String -> a`, the
    /// value track's only source-level BOTTOM. The register `src` holds the
    /// message as a `Value::String`; the instruction latches the run's fault
    /// with that text (the same clean channel the array holes use) and leaves
    /// `dst` unset, because a faulting expression has no value. It allocates
    /// nothing on the successful path — there is no successful path.
    ValueFault {
        /// Destination value register (left unset — never read).
        dst: usize,
        /// Value register holding the message.
        src: usize,
    },
    /// Latches the clean "array: undefined array element" fault. The only
    /// ever-instantiated copy lives in the program's synthetic hole fragment
    /// (see [`Ir::array_hole_frag`]) — forcing an unlisted position of an
    /// M8 `array`/`arrayFromAssocs` array runs it and faults.
    ValueArrayHoleFault,
    /// Move an arena ref between registers (`dst = src; src = None`) — an
    /// ownership transfer used at control-flow join points.
    ValueMove {
        /// Destination value register.
        dst: usize,
        /// Source value register (cleared by the move).
        src: usize,
    },
    /// Dispatch a collection operation.
    ValueCallBuiltin {
        /// Destination value register.
        dst: usize,
        /// Collection operation.
        op: ValueBuiltinOp,
        /// Argument value registers.
        args: Vec<usize>,
    },
    /// Dispatch an effect operation.
    ///
    /// For [`ValueEffectOp::RunST`] / [`ValueEffectOp::RunSTArray`] the single
    /// argument register holds the `ST` value; the interpreter runs the whole
    /// region and writes the region's result (`runST`) or its frozen
    /// `Array` (`runSTArray`) to `dst`. For the STRef/STArray operations the
    /// arguments are the operation's operands; the interpreter builds a
    /// [`Value::BuiltinCallable`](crate::arena::Value::BuiltinCallable) capturing
    /// them and writes that to `dst` (the `unST` field of the `ST` record the
    /// lowering wraps around it).
    ValueEffectOp {
        /// Destination value register.
        dst: usize,
        /// Effect operation.
        op: ValueEffectOp,
        /// Operand value registers.
        args: Vec<usize>,
    },
    /// Create a lazy binding: allocate a lazy [`Value::Callable`] (a thunk with
    /// a memo cell) + `Value::ThunkCell(Unforced)`.
    ValueLazy {
        /// Destination value register.
        dst: usize,
        /// Captured environment record register (arena ref).
        env: usize,
        /// Index into `Ir::fragments` (the suspended body).
        fragment: usize,
    },
    /// Force a value to WHNF, result into `dst`.
    ValueForce {
        /// Destination value register.
        dst: usize,
        /// Source value register.
        src: usize,
    },
    // ---- Whole-buffer value ops (B3-2: signal programs on the value track) ----
    // Each op operates on a `Value::Buffer(usize)` value register — the buffer
    // index IS the value register index (block-register 1:1 translation). The
    // physical memory is the program's `Vec<RegionHandle<T>>` table (SP-4
    // big-object memory); mutation is in-place via `with_data_mut`.
    /// Fill the destination buffer with a constant.
    ValueBufferConst {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Constant value to fill the whole buffer with.
        value: f64,
    },
    /// Materialize the k-th program input into the destination buffer. The
    /// input slice is copied into the buffer by `process()` before the value
    /// track runs; this instruction allocates the `Value::Buffer` marker.
    ValueBufferLoadInput {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Program input index.
        index: usize,
    },
    /// Read the previous tick's block-state slot into the destination buffer.
    ValueBufferStateRead {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// State slot to read.
        slot: usize,
    },
    /// Read from a delay line into the destination buffer (delay 0).
    ValueBufferDelayRead {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Delay line index.
        line: usize,
    },
    /// Unary op in place on the destination buffer.
    ValueBufferUn {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Unary operation.
        op: UnOp,
        /// Source value register (holds `Value::Buffer(src)`).
        src: usize,
    },
    /// Binary op combining two source buffers into the destination buffer.
    ValueBufferBin {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Binary operation.
        op: BinArith,
        /// First operand value register (holds `Value::Buffer(a)`).
        a: usize,
        /// Second operand value register (holds `Value::Buffer(b)`).
        b: usize,
    },
    /// Copy one buffer to another (wire).
    ValueBufferMove {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Source value register (holds `Value::Buffer(src)`).
        src: usize,
    },
    /// Fill a buffer with a scalar value register's Double payload.
    ValueBufferFill {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Source scalar value register (Double).
        src: usize,
    },
    /// Schedule a write of `src` buffer into a block-state slot (applied at
    /// tick end via the double-buffer swap).
    ValueBufferStateWrite {
        /// State slot to write.
        slot: usize,
        /// Source value register (holds `Value::Buffer(src)`).
        src: usize,
    },
    /// Push `src` buffer into a delay line.
    ValueBufferDelayWrite {
        /// Delay line index.
        line: usize,
        /// Source value register (holds `Value::Buffer(src)`).
        src: usize,
    },
    /// Call a whole-buffer built-in: `srcs` input buffers → `dst` output
    /// buffer(s) (consecutive registers for multi-output). Dispatches
    /// `Algorithm::process`/`MultichannelAlgorithm::process` over the buffers'
    /// `RegionHandle` slices (no copy at the FFI boundary).
    ///
    /// Scalar params are NOT value registers: constants are folded into
    /// `BuiltinInstance.params` at build (currying — the arrow's scalar args
    /// are applied at construction), live `?name`/`read_param` params flow via
    /// `param_bindings` → `set_param` before `process`. The `Algorithm` stays a
    /// pure function over its baked params.
    ValueCallForeign {
        /// Destination value register (first output; holds `Value::Buffer(dst)`).
        dst: usize,
        /// Source Buffer value registers (the arrow's explicit Buffer args).
        srcs: Vec<usize>,
        /// Index into [`Ir::builtins`].
        instance: usize,
    },
    /// Fill the destination buffer with a named parameter value.
    ValueBufferParamRead {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Index into [`Ir::params`].
        idx: usize,
    },
}

/// Layout for value-track persistent storage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValueLayout {
    /// Number of arena slots pre-allocated for the whole program.
    pub capacity: usize,
    /// Ref-slot budget of the pre-allocated payload buffer pool (collection and
    /// record element buffers served by `Arena::take_buf`).
    pub buffer_budget: usize,
    /// Number of per-tick value-state slots (feedback/delay of values).
    pub value_state_slots: usize,
}

/// Value arity of a function fragment.
///
/// A fragment's only cardinality the runtime cannot recover from a register
/// index is how many ARGUMENTS it takes: they are the leading value registers,
/// and [`run_call`](crate::backend::interp) needs the count without walking the
/// body. Results need no field — [`FragmentIr::output_value_regs`] already lists
/// them, so a separate count could only ever disagree with it.
///
/// There is deliberately **no** signal channel. A buffer is an ordinary
/// first-class value that flows through the same value track as a scalar, so
/// its arguments are `value_ins` like any other. The former `signal_ins` field
/// was a leftover of the deleted block track (removed in `b8fff9d`) and had no
/// reader from the day it was introduced; it is gone rather than repurposed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FuncSig {
    /// Number of value arguments.
    pub value_ins: usize,
}

/// A compiled function body: a fragment of the value track.
///
/// The fragment's value instructions reference fragment-local registers
/// `0..num_value_regs`; the interpreter executes them against a temporary
/// register slice appended to the program's value register store, offsetting
/// each register field by a per-call base (the instructions are reused across
/// calls, so they are never rewritten).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FragmentIr {
    /// Value-track blocks for the body.
    pub value_blocks: Vec<ValueBlock>,
    /// Entry block of the fragment's value track.
    pub entry: usize,
    /// Number of value registers (args + temps).
    pub num_value_regs: usize,
    /// Value register(s) holding the result.
    pub output_value_regs: Vec<usize>,
    /// Number of env capture cells the call's temporary frame must hold
    /// (the lambda's free variables, one per env Record field). Drives the
    /// build-time arena capacity bound.
    pub num_capture_cells: usize,
    /// Arity.
    pub sig: FuncSig,
}

/// A named function value: reference to a lowering-time definition.
#[derive(Debug, Clone, PartialEq)]
pub struct ValueFunc {
    /// Definition name.
    pub name: String,
    /// Number of value arguments.
    pub arity: usize,
}

/// Layout describing pre-allocated persistent storage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StateLayout {
    /// Number of block-level feedback state slots.
    pub block_state_slots: usize,
    /// Length (in samples) of each delay line.
    pub delay_lens: Vec<usize>,
    /// Number of program outputs. At most one: architecturally there are no
    /// signal programs (no output channels), so this is at most 1 — the
    /// program's single result is `Ir::result_reg`. Kept behind the channel
    /// legacy until Task 3 (single-input/single-output IR shape).
    pub num_outputs: usize,
}

/// A resolved built-in call site: its name, folded constant params, and kind.
/// Runtime instances are built from these by
/// [`WorldState::seat`](crate::program::WorldState::seat).
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinInstance {
    /// Registered built-in name.
    pub name: String,
    /// Folded constant params.
    pub params: Vec<f64>,
    /// Optional named resource (e.g. a tape loop) this built-in binds to.
    pub resource: Option<String>,
    /// Index into [`Ir::tapes`] of the shared tape cell this built-in binds to.
    /// The new `tape_loop` path resolves heads by index; the legacy named
    /// resource path uses [`Self::resource`] against an external registry.
    pub tape_index: Option<usize>,
    /// Sample vs block.
    pub kind: BuiltinKind,
    /// Number of signal input channels.
    pub signal_ins: usize,
    /// Number of signal output channels.
    pub signal_outs: usize,
    /// (arg_position, param_idx) dynamic param drivers.
    pub param_bindings: Vec<(usize, usize)>,
}

/// A named runtime parameter definition (a mutable control slot).
#[derive(Debug, Clone, PartialEq)]
pub struct ParamDef {
    /// Parameter name.
    pub name: String,
    /// Initial/default value.
    pub default: f64,
    /// Minimum (clamp lower bound).
    pub min: f64,
    /// Maximum (clamp upper bound).
    pub max: f64,
}

/// One runtime dictionary the program needs, as the IR's description of it.
///
/// A dictionary is the vtable of a `(class, type)` pair (design §3.1), built
/// once at [`WorldState::seat`](crate::program::WorldState::seat) into a
/// [`Value::Dictionary`](crate::arena::Value::Dictionary). The descriptor is
/// the compile-time half: it carries exactly what seat needs to assemble the
/// value, and nothing that a runtime dispatch would have to look up (no
/// names in the dispatch path — the strings here are metadata for the table,
/// the report, and diagnostics; the built value never holds them).
#[derive(Debug, Clone, PartialEq)]
pub struct DictDesc {
    /// The class this dictionary belongs to (`Num`, `Eq`, …).
    pub class: String,
    /// The instance-registry key of the type, from
    /// [`TypeEnv::value_type_key`](crate::types::ty::value_type_key) — falling
    /// back to the instance's head name exactly as the registry's own dispatch
    /// does. Sharing that identity is what stops a dictionary and its instance
    /// from ever disagreeing.
    pub ty_key: String,
    /// Whether `ty_key` names a buffer type.
    ///
    /// A kernel's availability can depend on the operand kind
    /// ([`has_instruction`](crate::kernels::has_instruction): `abs` is
    /// implemented for buffers, not scalar values), so the kind travels with
    /// the descriptor instead of being re-derived from the key's spelling.
    pub is_buffer: bool,
    /// Indices into [`Ir::dicts`] of this class's DIRECT superclass
    /// dictionaries, in the order the class declares them. A superclass's
    /// descriptor always precedes this one, so seat can build in a single
    /// forward pass.
    pub supers: Vec<usize>,
    /// Method slots in the class's declaration order, so a slot index resolves
    /// to the same method the compiler statically decided.
    pub methods: Vec<crate::arena::DictSlot>,
    /// The method name of each slot, parallel to [`Self::methods`].
    ///
    /// Purely metadata: it names the method in the unimplemented-kernel report
    /// and in diagnostics (a `DictSlot` itself is positional and nameless).
    /// The IR carries no class table, so without this the runtime table could
    /// not report *which* method a missing kernel belongs to.
    pub method_names: Vec<String>,
}

/// A `(class, type)` pair the program mentions whose dictionary could **not**
/// be described, with the reason.
///
/// Stage 2 builds every dictionary a flat vtable can express. The pairs it
/// cannot describe are recorded here rather than silently dropped, so a gap is
/// visible instead of looking like a pair the program never mentioned. The
/// reasons are:
///
/// * an abstract given-constraint witness (`C g` inside a constrained body) —
///   its dictionary ARRIVES as a parameter (design §3.7 step 3);
/// * a constraint-parameterised instance (`instance Monad m => Arrow (Kleisli
///   m)`) — its dictionary is a function of another dictionary (design §3.10);
/// * a pair whose superclass dictionary could not be built, so its superclass
///   field would dangle;
/// * a pair whose method body cannot be compiled as a standalone fragment (a
///   body that captures an enclosing value, which a dictionary built at seat
///   has no scope to snapshot);
/// * a pair with no registered instance.
#[derive(Debug, Clone, PartialEq)]
pub struct DictGap {
    /// The class whose dictionary is missing.
    pub class: String,
    /// The instance key, when the pair had a concrete type.
    pub ty_key: Option<String>,
    /// Why no descriptor was produced.
    pub reason: String,
}

/// A complete lowered program.
#[derive(Debug, Clone, PartialEq)]
pub struct Ir {
    /// Whether `main`'s statically inferred result type is `IO ()` (the
    /// [`ProgramRunner`](crate::program_runner::ProgramRunner) contract).
    ///
    /// The value track's closure-cell encoding represents `()` as
    /// `Double(0.0)` (a cell's un-set state is `Value::Void`, so a stored unit
    /// reads back as `0.0`). That makes the runner's runtime payload check
    /// ambiguous: `return ()` and `return 0.0` both arrive as `Double(0.0)`.
    /// This static flag resolves the ambiguity — the erased unit encoding is
    /// accepted only when `main` is typed `IO ()`.
    pub main_io_unit: bool,
    /// Whether the entry is an `IO t` action, for ANY `t` (Haskell 2010 §5.1:
    /// `main :: IO t`). The payload is DISCARDED at run time, so `t` is free.
    /// A source whose entry is not an `IO` action at all is still rejected.
    pub main_is_io: bool,
    /// Number of program inputs. At most one: architecturally there are no
    /// signal programs (no input channels) and lambdas take 0 or 1 arguments,
    /// so this is `0` or `1`.
    pub num_inputs: usize,
    /// Number of program outputs. At most one: architecturally there are no
    /// signal programs (no output channels) — the program's single result is
    /// [`Ir::result_reg`]. Kept behind the channel legacy; collapsing these
    /// fields to a fixed 0-input/single-value shape is deferred beyond Task 3
    /// (the value-track body already drives [`Ir::result_reg`] directly).
    pub num_outputs: usize,
    /// Persistent state layout.
    pub state: StateLayout,
    /// Built-in call-site descriptors, indexed by the `instance` field of
    /// [`Instr::CallSample`]/[`Instr::CallBlock`].
    pub builtins: Vec<BuiltinInstance>,
    /// Named parameter definitions, indexed by [`Instr::ReadParam::idx`].
    pub params: Vec<ParamDef>,
    /// Top-level value-track blocks: the program's single execution surface,
    /// executed once per run by
    /// [`exec_entry`](crate::backend::interp::exec_entry) directly (an ordinary
    /// top-level binding run at base 0 — no fragment wrapper, no `run_call`
    /// frame). Kept here for `max_drops`/`max_frag_cells`
    /// accounting, inspection, and the run itself.
    pub value_blocks: Vec<ValueBlock>,
    /// Entry block of the top-level value track.
    pub value_entry: usize,
    /// Number of value registers required.
    pub num_value_regs: usize,
    /// The register where the entry body's value landed: the program's single
    /// result. Set at lower time (`lw.value_regs_out[0]`) and captured by
    /// [`exec_entry`](crate::backend::interp::exec_entry) — which forces it to
    /// WHNF and copies it into [`WorldState::result`](crate::program::WorldState::result).
    /// Architecturally there are no signal programs (no output channels): every
    /// program is a value program whose result is one register — buffer results
    /// are `Value::Buffer(idx)` arena values, not channels.
    pub result_reg: usize,
    /// Named function values referenced by [`ValueInstr::ValueCallFunc`].
    pub value_funcs: Vec<ValueFunc>,
    /// Compiled function bodies, indexed by [`ValueInstr::ValueMakeClosure`]'s
    /// `fragment` field and dispatched by [`ValueInstr::ValueCallFunc`].
    /// Function bodies: fragments of the value track, dispatched by
    /// [`ValueInstr::ValueCallFunc`]. Shared via `Arc` so a dispatch shares the
    /// fragment without cloning it (no heap allocation on the RT path).
    pub fragments: Vec<std::sync::Arc<FragmentIr>>,
    /// The index of the program's synthetic hole fragment, `Some` iff lowering
    /// emitted it (the program lowered an `arrayFromAssocs` call). The one-shot
    /// fragment body is a single `ValueArrayHoleFault`; `arrayFromAssocs`
    /// shares ONE callable pointing at it across every unlisted position.
    pub array_hole_frag: Option<u32>,
    /// Number of value-register slots pre-allocated for the runtime function
    /// call stack: `max_call_depth × max_fragment_regs`, where
    /// `max_call_depth` is the total fragment count (a strict upper bound on
    /// the number of concurrently-active fragment frames — the acyclic
    /// contract forbids any fragment from recursing) and `max_fragment_regs`
    /// is the largest `FragmentIr::num_value_regs`.
    /// [`WorldState`](crate::program::WorldState) sizes its value-register
    /// store to `num_value_regs + max_call_regs`
    /// so [`run_call`](crate::backend::interp::run_call) never grows it
    /// on the RT path.
    pub max_call_regs: usize,
    /// Value-track persistent layout.
    pub value_state: ValueLayout,
    /// Number of program-level signal buffers (see
    /// [`WorldState::buffers_len`](crate::program::WorldState::buffers_len)). Each
    /// `Value::Buffer` index points into this table; the memory is carved from
    /// a [`BufferAllocator`](rill_core::memory::BufferAllocator) at build.
    pub num_buffers: usize,
    /// Program input → buffer-table index: input `k` is materialized by
    /// `process()` into `buffers[input_buffers[k]]` before the value track runs
    /// (parallel to [`Ir::num_inputs`]).
    pub input_buffers: Vec<usize>,
    /// Shared tape cells: one capacity per tape, indexed by
    /// [`BuiltinInstance::tape_index`]. Populated by lowering as it resolves
    /// inline `tape_loop <capacity>` constructor calls (a FRESH cell per call)
    /// and named `name = tape_loop <capacity>` declarations (one cell per
    /// name); the build allocates a `rill_core::buffer::SharedCell` per entry.
    pub tapes: Vec<usize>,
    /// The program's runtime dictionaries, in **topological** order: every
    /// descriptor's supers point at already-earlier entries, so
    /// [`WorldState::seat`](crate::program::WorldState::seat) builds them in
    /// one forward pass. One `Value::Dictionary` arena slot per entry, in this
    /// order (see [`WorldState::dicts`](crate::program::WorldState::dicts)).
    ///
    /// Populated by lowering from
    /// [`TypedProgram::dict_selections`](crate::types::infer::TypedProgram::dict_selections)
    /// plus the superclass closure each mentioned class declares. Empty for a
    /// program that mentions no class.
    pub dicts: Vec<DictDesc>,
    /// Pairs the program mentions whose dictionary this stage cannot
    /// describe. Empty for the programs stage 2 supports; see [`DictGap`].
    pub dict_gaps: Vec<DictGap>,
}

#[cfg(test)]
mod value_ir_tests {
    use super::*;

    #[test]
    fn value_layout_is_defaultable() {
        let l = ValueLayout::default();
        assert_eq!(l.capacity, 0);
        assert_eq!(l.value_state_slots, 0);
    }

    #[test]
    fn lazy_and_force_instructions_exist() {
        let _ = ValueInstr::ValueLazy {
            dst: 0,
            env: 1,
            fragment: 2,
        };
        let _ = ValueInstr::ValueForce { dst: 0, src: 1 };
    }
}

#[cfg(test)]
mod value_builtin_tests {
    use super::*;

    #[test]
    fn value_builtin_ops_exist() {
        let ops = [
            ValueBuiltinOp::Cons,
            ValueBuiltinOp::LazyCons,
            ValueBuiltinOp::Nil,
            ValueBuiltinOp::Head,
            ValueBuiltinOp::Tail,
            ValueBuiltinOp::Length,
            ValueBuiltinOp::Map,
            ValueBuiltinOp::Fold,
            ValueBuiltinOp::Filter,
            ValueBuiltinOp::ListEmpty,
            ValueBuiltinOp::InsertMap,
            ValueBuiltinOp::Lookup,
            ValueBuiltinOp::Member,
            ValueBuiltinOp::InsertSet,
            ValueBuiltinOp::MapEmpty,
            ValueBuiltinOp::SetEmpty,
            ValueBuiltinOp::ConcatMap,
            ValueBuiltinOp::AppendList,
            ValueBuiltinOp::ConcatString,
            ValueBuiltinOp::ShowDouble,
            ValueBuiltinOp::ShowInt,
            ValueBuiltinOp::ShowInteger,
            ValueBuiltinOp::ShowBool,
            ValueBuiltinOp::ArrayFromList,
            ValueBuiltinOp::ArrayBounds,
            ValueBuiltinOp::ArrayElems,
            ValueBuiltinOp::ArrayIndexFlat,
            ValueBuiltinOp::ArrayUpdate,
            ValueBuiltinOp::ArrayAccum,
            ValueBuiltinOp::ArrayFromBuffer,
            ValueBuiltinOp::BufferFromArray,
            ValueBuiltinOp::BufferFromDouble,
            ValueBuiltinOp::ListRange,
            ValueBuiltinOp::ArrayFromListChecked,
            ValueBuiltinOp::ArrayFromAssocs,
            ValueBuiltinOp::ArraySeed,
            ValueBuiltinOp::Gcd,
            ValueBuiltinOp::RatioPercent,
        ];
        assert_eq!(ops.len(), 38);
    }
}
