//! Flat, register-machine intermediate representation.
//!
//! The IR computes the program's single output sample from its input sample(s)
//! using a scratch register file (cleared per run) plus `@` delay lines and
//! built-in instances, which are the only state that survives a run.
//! Instructions are in evaluation order; each writes exactly one register (SSA-like).
//!
//! The interpreter executes this per sample. The future Cranelift backend
//! consumes the same structure.

use crate::builtin::BuiltinKind;
use num_bigint::BigInt;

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
    // `Nil` was here: the `list` primitive, an rill extension Haskell 2010 does
    // not declare (GHC: `Variable not in scope: list`). The empty list is `[]`,
    // built by the `ValueConstructNil` INSTRUCTION, which stays.
    /// Read the first element of a list (a `Maybe`).
    Head,
    /// Drop the first element of a list.
    Tail,
    /// Count the elements of a list/set/map (an immutable array reports its
    /// flat element count — see `arrayElems`).
    Length,
    /// Map a function over a list.
    Map,
    /// Keep the elements of a list satisfying a predicate.
    Filter,
    /// Allocate an empty list with a capacity.
    ListEmpty,
    // `InsertMap`, `Lookup`, `Member`, `InsertSet`, `MapEmpty` and `SetEmpty`
    // were here. Haskell 2010 §6.3 declares no `Map` and no `Set`, and carrying
    // them forced `insert` to mean one operation at two arguments and another at
    // three. They return as ordinary modules whose operations are CLASS METHODS.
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
    /// Which literal constructor a value's magnitude maps to (`__integer_tag`):
    /// 0 fits `Int#`, 1 is positive beyond it, 2 negative beyond it. A function
    /// of the VALUE, never of a type variable (design 2026-11-02 §1.2).
    IntegerTag,
    /// The `ByteArray#` length a magnitude would occupy
    /// (`__integer_magnitude_bytes`): whole 8-byte limbs, never minimal bytes.
    IntegerMagnitudeBytes,
    /// The Prelude-internal bottom (`__fault message`): a `String` operand whose
    /// result the call site decides, because bottom inhabits every type.
    Fault,
    // ---- Unary numeric primitives, ONE PER (operation, representation) ----
    //
    // The shape `ShowInt`/`ShowInteger` already uses. NOT one kernel per
    // OPERATION with a type tag: measured on GHC 9.10.3, `a = I# 42#` and
    // `b = IS 42#` are the same tag over the same `Int#` payload, so a tag
    // cannot say whether to wrap or to stay exact. The NAME says it.
    /// `__negate_int` — `Int`'s `negate`, wrapping (`0i64.wrapping_sub`).
    NegateInt,
    /// `__negate_integer` — `Integer`'s `negate`, exact.
    NegateInteger,
    /// `__negate_double` — `Double`'s `negate`.
    NegateDouble,
    /// `__abs_int` — `Int`'s `abs`, `wrapping_abs`, so `abs minBound` stays
    /// NEGATIVE (GHC 9.10.3 prints `-9223372036854775808`).
    AbsInt,
    /// `__abs_integer` — `Integer`'s `abs`, exact.
    AbsInteger,
    /// `__abs_double` — `Double`'s `abs`.
    AbsDouble,
    /// `__signum_int` — `Int`'s `signum`.
    SignumInt,
    /// `__signum_integer` — `Integer`'s `signum`.
    SignumInteger,
    /// `__signum_double` — `Double`'s `signum`.
    SignumDouble,
    // ---- Ordering primitives, ONE DECLARATION PER TYPE ----
    //
    // A type supplies TWO facts — `(==)` and `(<)` — and `Ord.compare` is then
    // written IN THE LANGUAGE on top of them, exactly as GHC defines it:
    //
    //   compare x y = if x < y then LT else if x == y then EQ else GT
    //
    // There is deliberately no `__compare_*`: the three-way order is a
    // LANGUAGE-expressible operation (two branches over two primitives), so it
    // is not a primitive. These are the less-than bodies it rests on.
    //
    // One name per type for the same reason the arithmetic has one: `Int` and
    // `Integer` share a runtime shape, so the DECLARATION is what says whether
    // to compare 64-bit words or arbitrary-precision values. `Double` needs its
    // own because IEEE comparison is not a total order (`NaN` is unordered),
    // which is why `Ord Double` cannot be a structural comparison.
    /// `__lt_int` — `Int`'s `(<)`, 64-bit signed.
    LtInt,
    /// `__lt_integer` — `Integer`'s `(<)`, arbitrary precision.
    LtInteger,
    /// `__lt_double` — `Double`'s `(<)`, IEEE 754.
    LtDouble,
    /// `__lt_char` — `Char`'s `(<)`, by code point.
    LtChar,
    /// `__eq_int` — `Int`'s `(==)`, 64-bit.
    EqInt,
    /// `__eq_integer` — `Integer`'s `(==)`, arbitrary precision.
    EqInteger,
    /// `__eq_double` — `Double`'s `(==)`, IEEE 754 (so `NaN == NaN` is False).
    EqDouble,
    /// `__eq_char` — `Char`'s `(==)`, by code point.
    EqChar,
    // ---- `Integral` primitives, ONE DECLARATION PER (operation, type) ----
    //
    // `quot`/`rem`/`div`/`mod` are the four division methods of §6.4.2 and
    // `toInteger` is the widening. Each is a `ValueBuiltinOp` declaration for
    // the same reason every other one is: `Int` and `Integer` share a runtime
    // shape, so the DECLARATION is the
    // only thing that can say whether to wrap at 64 bits or stay exact.
    //
    // `quot` and `div` differ in ROUNDING, not in kind: `quot` truncates toward
    // zero, `div` toward negative infinity, and their remainders (`rem`/`mod`)
    // take the dividend's and the divisor's sign respectively. Report §6.4.2:
    // `(-7) quot 2 = -3`, `(-7) div 2 = -4`, `(-7) rem 2 = -1`, `(-7) mod 2 = 1`.
    /// `__quot_int` — `Int`'s `quot`, truncating toward zero.
    QuotInt,
    /// `__quot_integer` — `Integer`'s `quot`, exact.
    QuotInteger,
    /// `__rem_int` — `Int`'s `rem`, the truncating division's remainder.
    RemInt,
    /// `__rem_integer` — `Integer`'s `rem`, exact.
    RemInteger,
    /// `__div_int` — `Int`'s `div`, flooring.
    DivInt,
    /// `__div_integer` — `Integer`'s `div`, exact.
    DivInteger,
    /// `__mod_int` — `Int`'s `mod`, the flooring division's remainder.
    ModInt,
    /// `__mod_integer` — `Integer`'s `mod`, exact.
    ModInteger,
    /// `__to_integer_int` — `Int`'s `toInteger`, the widening.
    ToIntegerInt,
    /// `__to_integer_integer` — `Integer`'s `toInteger`, the identity.
    ToIntegerInteger,
    /// `__negate_buffer` — `Num (FixedBuffer e)`'s `negate`, whole block.
    NegateBuffer,
    /// `__abs_buffer` — the buffer instance's `abs`, element-wise.
    AbsBuffer,
    /// `__signum_buffer` — the buffer instance's `signum`, element-wise.
    SignumBuffer,
    /// `__recip_double` — `Fractional Double`'s `recip`.
    RecipDouble,
    /// `__recip_buffer` — `Fractional (FixedBuffer a)` / `(Tape a)`'s `recip`,
    /// element-wise. A block is not a number, so it needs its own name.
    RecipBuffer,
    // ---- Binary ring operations, ONE DECLARATION PER TYPE ----
    //
    // `(+)` is a `Num` METHOD, and a method needs a BODY. These are the bodies'
    // operations: `(+) x y = __add_int x y`. One per type, because `Int` and
    // `Integer` are both `Sum(tag 0, [IntHash …])` at run time — the runtime
    // cannot tell them apart, so the DECLARATION has to.
    /// `__add_int` — `Int`'s `(+)`, wrapping.
    AddInt,
    /// `__add_integer` — `Integer`'s `(+)`, exact.
    AddInteger,
    /// `__add_double` — `Double`'s `(+)`.
    AddDouble,
    /// `__sub_int` — `Int`'s `(-)`, wrapping.
    SubInt,
    /// `__sub_integer` — `Integer`'s `(-)`, exact.
    SubInteger,
    /// `__sub_double` — `Double`'s `(-)`.
    SubDouble,
    /// `__mul_int` — `Int`'s `(*)`, wrapping.
    MulInt,
    /// `__mul_integer` — `Integer`'s `(*)`, exact.
    MulInteger,
    /// `__mul_double` — `Double`'s `(*)`.
    MulDouble,
    /// `__from_integer_int/_integer/_double` — `fromInteger`, one per TARGET
    /// track. §6.4.1 makes the argument an `Integer` and the RESULT the
    /// instance's type, so the target is the declaration's business.
    FromIntegerInt,
    FromIntegerInteger,
    FromIntegerDouble,
    /// `__from_rational_double` — `Fractional Double`'s `fromRational`.
    FromRationalDouble,
    /// `__from_integer_buffer` — `Num (FixedBuffer e)`'s `fromInteger`: the
    /// whole block is FILLED with the scalar, which is what a buffer's
    /// `fromInteger` means.
    FromIntegerBuffer,
    /// `__from_rational_buffer` — `Fractional (FixedBuffer e)`'s
    /// `fromRational`, the same block fill.
    FromRationalBuffer,
    /// The BUFFER ring operations, one name for the whole family (the element
    /// type is `a`, so one declaration covers every block).
    AddBuffer,
    SubBuffer,
    MulBuffer,
    DivBuffer,
    /// `__div_double` — `Fractional Double`'s `(/)`.
    ///
    /// There is no `__div_int`/`__div_integer`: §6.4.4 gives `Fractional` only
    /// `Double` (and `Float`), so an `Int` division arrives as `Integral`'s
    /// `quot`/`div`, not as `(/)`.
    DivDouble,
    // ---- Immutable array storage (flat, type-agnostic primitives) ----
    // Every index computation lives in the language (`Ix`); the interpreter
    // only ever sees a stored `Tuple2 i i`, flat element lists and flat offsets.
    /// Build an immutable array from its bounds and flat element list:
    /// `arrayFromList bounds elems`.
    ArrayFromList,
    /// Read the stored bounds (`Tuple2 i i`) back out: `arrayBounds arr`.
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
    /// Element-wise comparison of two signal buffers, answering the three-way
    /// `Ordering` tag (0 = LT, 1 = EQ, 2 = GT).
    ///
    /// `Eq`/`Ord` FOR A BUFFER are lawful — unlike `Num`, a comparison only
    /// READS, so no effect escapes through a pure-looking method. What a buffer
    /// cannot be is a `Num` (see `bufferFromDouble`), because `(+)` promises a
    /// fresh value while a block addition writes in place.
    ///
    /// The comparison is over the SAMPLES, lexicographically, shorter-is-less on
    /// a common prefix. Comparing the handles would compare ADDRESSES: two
    /// distinct blocks with equal contents would differ, and a block would equal
    /// its own alias. This is the same rule `Array` uses for its elements.
    ///
    /// It copies nothing: both operands are read in place through their pages,
    /// which is why it is a primitive rather than `arrayFromBuffer` + `==` (that
    /// round trip allocates an array per comparison).
    BufferCompare,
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
    /// a `Tuple2 Int Int`, so it is Int-only by construction.
    ListRange,
    /// `arrayFromList` with the STRICT length check behind the language-level
    /// `listArray`: `arrayFromListChecked bounds rangeSize elems`. A mismatch
    /// between the element count and `rangeSize` (computed by the language from
    /// the `Ix` instance) latches a clean fault instead of building a
    /// mis-indexed array.
    ArrayFromListChecked,
    /// Build an immutable array from its bounds and an index-typed
    /// `List (Tuple2 i e)` of associations: every unlisted position becomes one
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

impl ValueEffectOp {
    /// How many OPERANDS this effect consumes from source.
    ///
    /// The region token (`World`/`STState`) is supplied by the call site, not by
    /// a source argument, so it is NOT counted. Lowering asks this to check a
    /// call's argument count and to know when a curried callable has received
    /// enough to run.
    ///
    /// This used to be spelled THREE times in `lower.rs` (once for the STArray
    /// family, once for STM, once for the streams). One table now, and the
    /// interpeter's own reads agree with it.
    pub fn operand_arity(self) -> usize {
        use ValueEffectOp::*;
        match self {
            // Niladic.
            Retry => 0,
            // Unary: the region entry, the single-handle readers, and the
            // one-argument stream/STM constructors.
            RunST | RunSTArray | NewStRef | ReadStRef | NewTVar | ReadTVar | Atomically
            | GetArrayBounds | GetArrayElems | StreamMakeInput | StreamMakeOutput
            | StreamToList | StreamFromList | StreamRead | StreamUnread | StreamAtEnd | ForkIO => 1,
            // Binary.
            WriteStRef | ModifyStRef | WriteTVar | OrElse | StreamWrite | StreamConnect
            | ReadArrayFlat | BufferFill => 2,
            // Ternary.
            NewArrayFlat | NewArrayFromListFlat | WriteArrayFlat | ModifyArrayFlat | NewBuffer => 3,
        }
    }
}

impl ValueBuiltinOp {
    /// Every variant, for translation-coverage tests.
    #[cfg(test)]
    pub(crate) fn all_for_test() -> &'static [ValueBuiltinOp] {
        use ValueBuiltinOp::*;
        &[
            Cons,
            LazyCons,
            Head,
            Tail,
            Length,
            Map,
            Filter,
            ListEmpty,
            ConcatMap,
            AppendList,
            ConcatString,
            ShowDouble,
            ShowInt,
            ShowInteger,
            IntegerTag,
            IntegerMagnitudeBytes,
            Fault,
            NegateInt,
            NegateInteger,
            NegateDouble,
            AbsInt,
            AbsInteger,
            AbsDouble,
            SignumInt,
            SignumInteger,
            SignumDouble,
            LtInt,
            LtInteger,
            LtDouble,
            LtChar,
            EqInt,
            EqInteger,
            EqDouble,
            EqChar,
            QuotInt,
            QuotInteger,
            RemInt,
            RemInteger,
            DivInt,
            DivInteger,
            ModInt,
            ModInteger,
            ToIntegerInt,
            ToIntegerInteger,
            NegateBuffer,
            AbsBuffer,
            SignumBuffer,
            RecipDouble,
            RecipBuffer,
            AddInt,
            AddInteger,
            AddDouble,
            SubInt,
            SubInteger,
            SubDouble,
            MulInt,
            MulInteger,
            MulDouble,
            FromIntegerInt,
            FromIntegerInteger,
            FromIntegerDouble,
            FromRationalDouble,
            FromIntegerBuffer,
            FromRationalBuffer,
            AddBuffer,
            SubBuffer,
            MulBuffer,
            DivBuffer,
            DivDouble,
            ArrayFromList,
            ArrayBounds,
            ArrayElems,
            ArrayIndexFlat,
            ArrayUpdate,
            ArrayAccum,
            ArrayFromBuffer,
            BufferFromArray,
            BufferCompare,
            BufferFromDouble,
            ListRange,
            ArrayFromListChecked,
            ArrayFromAssocs,
            ArraySeed,
            Gcd,
            RatioPercent,
        ]
    }
}

impl ValueEffectOp {
    /// Every variant, for translation-coverage tests.
    #[cfg(test)]
    pub(crate) fn all_for_test() -> &'static [ValueEffectOp] {
        use ValueEffectOp::*;
        &[
            RunST,
            NewStRef,
            ReadStRef,
            WriteStRef,
            ModifyStRef,
            NewArrayFlat,
            ReadArrayFlat,
            WriteArrayFlat,
            ModifyArrayFlat,
            GetArrayBounds,
            GetArrayElems,
            NewArrayFromListFlat,
            RunSTArray,
            NewBuffer,
            BufferFill,
            Atomically,
            Retry,
            NewTVar,
            ReadTVar,
            WriteTVar,
            OrElse,
            ForkIO,
            StreamFromList,
            StreamToList,
            StreamWrite,
            StreamRead,
            StreamAtEnd,
            StreamUnread,
            StreamConnect,
            StreamMakeInput,
            StreamMakeOutput,
        ]
    }
}

impl ValueBuiltinOp {
    /// How many arguments this operation consumes.
    ///
    /// MEASURED from the interpreter's own reads: the highest `args[i]` each arm
    /// touches, plus one. An operation of arity `n` is `n` UNARY applications
    /// (`f a b` is `(f a) b`, Haskell 2010 §4.3.3), so this number says when a
    /// curried `BuiltinCallable` has received enough to RUN — not how wide an
    /// instruction is.
    ///
    /// Exhaustive on purpose: adding a variant fails to compile until its arity
    /// is stated, so the table cannot silently drift from the interpreter.
    /// The operation a source NAME denotes, with no arity involved.
    ///
    /// ONE table, for the two passes that must agree about a primitive's shape:
    /// inference (to type a PARTIAL application: `map f` is `[a] -> [b]`) and
    /// lowering (to build the chain). Before this, lowering carried its own
    /// `(name, nargs)` pairs and inference its own `match args.len()`, so
    /// "how many arguments does `fold` take" was answered twice and could
    /// disagree.
    ///
    /// `nargs` is deliberately absent: an operation's arity is the length of
    /// its signature, stated once in [`Self::arity`], not a property of a
    /// particular call site.
    pub fn of_name(name: &str) -> Option<ValueBuiltinOp> {
        use ValueBuiltinOp::*;
        Some(match name {
            // `:` is NOT here: it is the list CONSTRUCTOR (§3.7), declared by
            // `Compiler` with its fields and lowered by the constructor path.
            // `cons` used to map here, and it is not a Haskell 2010 name at all.
            "head" => Head,
            "tail" => Tail,
            "map" => Map,
            "filter" => Filter,
            "concatMap" => ConcatMap,
            "__append_list" => AppendList,
            "__concat_string" => ConcatString,
            "arrayFromList" => ArrayFromList,
            "arrayBounds" => ArrayBounds,
            "arrayElems" => ArrayElems,
            "arrayIndexFlat" => ArrayIndexFlat,
            "arrayUpdate" => ArrayUpdate,
            "arrayAccum" => ArrayAccum,
            "arrayFromBuffer" => ArrayFromBuffer,
            "bufferFromArray" => BufferFromArray,
            "bufferFromDouble" => BufferFromDouble,
            "bufferCompare" => BufferCompare,
            "arrayFromAssocs" => ArrayFromAssocs,
            "arraySeed" => ArraySeed,
            "listRange" => ListRange,
            "arrayFromListChecked" => ArrayFromListChecked,
            // Reserved spellings, resolved by NAME here and by the prelude's
            // instance bodies. A program cannot intercept them: `Compiler`
            // declares them, and §5.5.2 means its own chain never reaches a
            // user module (measured: with the program redeclaring a `Compiler`
            // name, `resolve` FROM the prelude still answers `Compiler`).
            "__negate_int" => NegateInt,
            "__negate_integer" => NegateInteger,
            "__negate_double" => NegateDouble,
            "__abs_int" => AbsInt,
            "__abs_integer" => AbsInteger,
            "__abs_double" => AbsDouble,
            "__signum_int" => SignumInt,
            "__signum_integer" => SignumInteger,
            "__signum_double" => SignumDouble,
            "__lt_int" => LtInt,
            "__lt_integer" => LtInteger,
            "__lt_double" => LtDouble,
            "__lt_char" => LtChar,
            "__eq_int" => EqInt,
            "__eq_integer" => EqInteger,
            "__eq_double" => EqDouble,
            "__eq_char" => EqChar,
            "__quot_int" => QuotInt,
            "__quot_integer" => QuotInteger,
            "__rem_int" => RemInt,
            "__rem_integer" => RemInteger,
            "__div_int" => DivInt,
            "__div_integer" => DivInteger,
            "__mod_int" => ModInt,
            "__mod_integer" => ModInteger,
            "__to_integer_int" => ToIntegerInt,
            "__to_integer_integer" => ToIntegerInteger,
            // Buffer instances (`Num (FixedBuffer e)`) keep their own
            // whole-block operations; they are not scalar and have no payload
            // reader to classify.
            "__abs_buffer" => AbsBuffer,
            "__negate_buffer" => NegateBuffer,
            "__signum_buffer" => SignumBuffer,
            "__add_int" => AddInt,
            "__add_integer" => AddInteger,
            "__add_double" => AddDouble,
            "__sub_int" => SubInt,
            "__sub_integer" => SubInteger,
            "__sub_double" => SubDouble,
            "__mul_int" => MulInt,
            "__mul_integer" => MulInteger,
            "__mul_double" => MulDouble,
            "__div_double" => DivDouble,
            "__from_integer_int" => FromIntegerInt,
            "__from_integer_integer" => FromIntegerInteger,
            "__from_integer_double" => FromIntegerDouble,
            "__from_rational_double" => FromRationalDouble,
            "__from_integer_buffer" => FromIntegerBuffer,
            "__from_rational_buffer" => FromRationalBuffer,
            "__add_buffer" => AddBuffer,
            "__sub_buffer" => SubBuffer,
            "__mul_buffer" => MulBuffer,
            "__div_buffer" => DivBuffer,
            // The PRELUDE's reserved kernels. They are `Decl::Builtin`s in
            // `Compiler` like every other primitive, so they answer here too —
            // `of_name` is the ONE `name → operation` table, and a second one
            // in a lowering pass is what made a migrated primitive report
            // "unknown collection op".
            "__fault" => Fault,
            "__gcd" => Gcd,
            "__ratio_percent" => RatioPercent,
            "__show_double" => ShowDouble,
            "__show_int" => ShowInt,
            "__show_integer" => ShowInteger,
            "__integer_tag" => IntegerTag,
            "__integer_magnitude_bytes" => IntegerMagnitudeBytes,
            _ => return None,
        })
    }

    pub fn arity(self) -> usize {
        use ValueBuiltinOp::*;
        match self {
            // Niladic: the empty containers.
            ListEmpty => 0,
            // Unary.
            Length
            | Head
            | Tail
            | ArrayBounds
            | ArrayElems
            | ListRange
            | ArrayFromBuffer
            | BufferFromArray
            | BufferFromDouble
            | ShowDouble
            | ShowInt
            | ShowInteger
            | IntegerTag
            | IntegerMagnitudeBytes
            | Fault
            | NegateInt
            | NegateInteger
            | NegateDouble
            | AbsInt
            | AbsInteger
            | AbsDouble
            | SignumInt
            | SignumInteger
            | SignumDouble
            | NegateBuffer
            | AbsBuffer
            | SignumBuffer
            | RecipDouble
            | RecipBuffer
            | ToIntegerInt
            | ToIntegerInteger => 1,
            // Binary.
            Cons | LazyCons | Map | Filter | ConcatMap | AppendList | ConcatString
            | ArrayFromList | ArrayIndexFlat | Gcd | RatioPercent | ArrayUpdate | AddInt
            | AddInteger | AddDouble | SubInt | SubInteger | SubDouble | MulInt | MulInteger
            | MulDouble | DivDouble | AddBuffer | SubBuffer | MulBuffer | DivBuffer | LtInt
            | LtInteger | LtDouble | LtChar | EqInt | EqInteger | EqDouble | EqChar | QuotInt
            | QuotInteger | RemInt | RemInteger | DivInt | DivInteger | ModInt | ModInteger
            | BufferCompare => 2,
            FromIntegerInt | FromIntegerInteger | FromIntegerDouble | FromRationalDouble
            | FromIntegerBuffer | FromRationalBuffer => 1,
            // Ternary. `arraySeed`/`arrayFromAssocs` take the bounds, the SIZE
            // (computed in the language by `rangeSize b`) and the seed/flat
            // assocs — the shape `Data.Array.Base` gives `unsafeArray`, which
            // receives `[(Int, e)]` and never inspects the bounds' shape.
            ArrayFromListChecked | ArrayAccum | ArraySeed | ArrayFromAssocs => 3,
        }
    }
}

/// A value-track effect operation (the ST/region and IO-stream primitives).
///
/// The ST operations are first-class: lowered to
/// [`Value::BuiltinCallable`](crate::arena::Value::BuiltinCallable), captured
/// with their arguments and applied to the region's STState token by the
/// enclosing `ST` record's `unST` closure. `RunST`/`RunSTArray` are emitted
/// as an `Op::Effect` — they consume an `ST` value and
/// run its region, the latter freezing the region's `STArray` result.
///
/// The IO-stream operations use the same shape: lowered to a `BuiltinCallable`
/// and applied to the `World` token by the enclosing `IO` record's `unIO`
/// closure. They read and mutate the program's
/// [`WorldState`](crate::program::WorldState), which is the runtime
/// realization of `realWorld`.
/// The one place a NAME denotes an effect primitive.
///
/// A name that lowers to a [`ValueEffectOp`] is not a call: it is an
/// INSTRUCTION, and its typing rule (`runST`'s rank-2 application, the ST
/// primitives' region phantom) is its own. Before this table the mapping was
/// re-written at 23 `match name { "x" => Some(ValueEffectOp::…) }` sites spread
/// through `lower.rs`, so a rename silently changed semantics and a new
/// primitive had to be added in every one.
///
/// The ARITY of each is its signature's (see `builtin_sigs`), so it is not
/// repeated here.
pub fn effect_op_of(name: &str) -> Option<ValueEffectOp> {
    Some(match name {
        "runST" => ValueEffectOp::RunST,
        "runSTArray" => ValueEffectOp::RunSTArray,
        "atomically" => ValueEffectOp::Atomically,
        "retry" => ValueEffectOp::Retry,
        "orElse" => ValueEffectOp::OrElse,
        "forkIO" => ValueEffectOp::ForkIO,
        "newTVar" => ValueEffectOp::NewTVar,
        "readTVar" => ValueEffectOp::ReadTVar,
        "writeTVar" => ValueEffectOp::WriteTVar,
        "newSTRef" => ValueEffectOp::NewStRef,
        "readSTRef" => ValueEffectOp::ReadStRef,
        "writeSTRef" => ValueEffectOp::WriteStRef,
        "modifySTRef" => ValueEffectOp::ModifyStRef,
        "newArrayFlat" => ValueEffectOp::NewArrayFlat,
        "readArrayFlat" => ValueEffectOp::ReadArrayFlat,
        "writeArrayFlat" => ValueEffectOp::WriteArrayFlat,
        "modifyArrayFlat" => ValueEffectOp::ModifyArrayFlat,
        "getBounds" => ValueEffectOp::GetArrayBounds,
        "getElems" => ValueEffectOp::GetArrayElems,
        "newArrayFromListFlat" => ValueEffectOp::NewArrayFromListFlat,
        "newBuffer" => ValueEffectOp::NewBuffer,
        "bufferFillInPlace" => ValueEffectOp::BufferFill,
        "fromList" => ValueEffectOp::StreamFromList,
        // `readAll`, NOT `toList`: the name belongs to `Data.Foldable`'s class
        // method (MEASURED on GHC 9.10.3: `toList` is `Variable not in scope`
        // without `import Data.Foldable`). io-streams spells its drain `toList`
        // too, but in its OWN module and always qualified (`Streams.toList`), so
        // there is no collision there; rill's modules cannot qualify, so the
        // stream drain gets a distinct name. The opcode is still `StreamToList`.
        "readAll" => ValueEffectOp::StreamToList,
        "write" => ValueEffectOp::StreamWrite,
        "read" => ValueEffectOp::StreamRead,
        "atEnd" => ValueEffectOp::StreamAtEnd,
        "unread" => ValueEffectOp::StreamUnread,
        "connect" => ValueEffectOp::StreamConnect,
        "makeInputStream" => ValueEffectOp::StreamMakeInput,
        "makeOutputStream" => ValueEffectOp::StreamMakeOutput,
        _ => return None,
    })
}

/// Temporary migration bridge: maps an unmigrated builtin SYMBOL to the old
/// `ValueBuiltinOp` variant the lowering bridge still consumes. Removed when
/// every family is registry-backed (final task of the STG unified-builtins
/// plan).
pub(crate) fn legacy_symbol_op(symbol: &str) -> Option<ValueBuiltinOp> {
    match symbol {
        "__recip_double" => return Some(ValueBuiltinOp::RecipDouble),
        "__recip_buffer" => return Some(ValueBuiltinOp::RecipBuffer),
        ":" => return Some(ValueBuiltinOp::LazyCons),
        _ => {}
    }
    if matches!(symbol, "cons" | "length" | "listEmpty" | "__error_fault") {
        return None;
    }
    ValueBuiltinOp::of_name(symbol)
}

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
    /// current region. `bounds` is the stored `Tuple2 i i` value, `n` the flat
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
    /// `getBounds a`: read the cell's stored bounds back out as a `Tuple2 i i`.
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
    /// `newBufferFlat n init`: allocate a mutable block of `n` samples in the
    /// current region and return an `STBuffer s e` naming it.
    ///
    /// The block is a `Value::Buffer` over a `RegionHandle`, so it is a TYPED,
    /// reference-counted value rather than an index into the world's cell
    /// table — which is what `rill-core`'s `region` module exists for. Every
    /// operation below therefore runs a whole-block kernel over contiguous
    /// memory instead of walking per-sample refs.
    NewBuffer,
    /// `bufferFillInPlace v b`: write `v` into EVERY sample of `b`.
    ///
    /// In place: the block is the operand's own page, so no second page is
    /// taken and no physical representation is copied. This is a buffer's
    /// `pure` — the shape `liftA2 f b (pure v)` needs.
    BufferFill,
    /// `atomically st`: run the transaction to completion, or restart it from
    /// the START if it reaches `retry`.
    ///
    /// The body is run WHOLE per attempt — there is no resumption in the middle
    /// (that would need continuations). `retry` therefore costs a re-run, which
    /// is exactly what GHC does: a retried transaction's writes are discarded
    /// and its body starts again.
    Atomically,
    /// `retry`: abandon the current transaction attempt.
    Retry,
    /// `newTVar v`: allocate a transactional variable holding `v`.
    NewTVar,
    /// `readTVar t`: the variable's current value (recorded for validation).
    ReadTVar,
    /// `writeTVar t v`: log a write (nothing is stored until commit).
    WriteTVar,
    /// `orElse a b`: run `a`; if it retries, run `b`.
    OrElse,
    /// `forkIO action`: schedule an `IO ()` action to run later, in its own
    /// region, and return immediately.
    ///
    /// GHC's `forkIO :: IO () -> IO ThreadId`; the thread id is not modelled
    /// yet, so this yields unit. The action runs in the SAME world (a thread is
    /// a region here), which is why no data crosses a boundary to deliver it.
    ForkIO,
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

/// The numeric TRACK an `Op::Builtin(FromInteger*)` /
/// `FromRationalDouble` conversion builds its result on.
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

/// What a [`FragmentIr`]'s body IS.
///
/// Two shapes, one callable: a body written in the language is a block graph,
/// and a body that implements a class method is interpreter code. The
/// distinction exists so an OPERATOR can be a method without a second call
/// mechanism — `(+)` is a closure over one of these, exactly like a user
/// function, and only [`FragmentIr::run`]-time dispatch tells them apart.
#[derive(Debug, Clone, PartialEq)]
pub enum FragmentBody {
    /// A body written in the language: walk these blocks.
    Blocks {
        /// Value-track blocks for the body.
        value_blocks: Vec<ValueBlock>,
        /// Entry block of the fragment's value track.
        entry: usize,
    },
    /// A body implemented by the compiler: one Rust primitive, applied the same
    /// way a `Blocks` body is.
    ///
    /// The distinction belongs HERE and not beside the dictionary slot: what a
    /// body IS changes how it RUNS, which is the fragment's business, while the
    /// plan only needs to know that a slot has a fragment. Measured: the
    /// one-variant `SlotKind` that used to carry this was compared against
    /// itself and then discarded at its only reader.
    ///
    /// The map to Rust is `PrimOp::Value(op)` — the same operand a curried
    /// builtin callable runs — so a `Builtin` body needs no second call
    /// mechanism: `exec_value_call_builtin` is the one executor.
    Builtin {
        /// The primitive this body runs.
        op: crate::ir::ValueBuiltinOp,
        /// The body's ARITY: how many arguments it consumes before it runs.
        ///
        /// A fragment's shape is its TYPE (`Thunk(a, r)` is an arrow), and a
        /// builtin body states the same fact here because its blocks do not
        /// exist to carry it.
        arity: usize,
    },
}

impl Stmt {
    /// Whether this statement SUSPENDS its computation instead of running it.
    pub fn is_suspended(&self) -> bool {
        let Stmt::Let { rhs, .. } = self;
        match rhs {
            Rhs::Closure { lazy, .. } => *lazy,
            Rhs::Prim {
                op: Op::Apply { lazy },
                ..
            } => *lazy,
            _ => false,
        }
    }

    /// Visit the registers this statement READS.
    pub fn for_each_operand(&self, mut f: impl FnMut(usize)) {
        let Stmt::Let { rhs, .. } = self;
        match rhs {
            Rhs::Atom(Atom::Reg(r)) => f(*r),
            Rhs::Atom(Atom::Lit(_)) => {}
            Rhs::Con { fields, .. } => {
                for a in fields {
                    atom_operand(a, &mut f);
                }
            }
            Rhs::Closure { captures, .. } => {
                for a in captures {
                    atom_operand(a, &mut f);
                }
            }
            Rhs::Prim { args, .. } => {
                for a in args {
                    atom_operand(a, &mut f);
                }
            }
        }
    }

    /// Visit the register this statement WRITES, if any.
    pub fn for_each_result(&self, mut f: impl FnMut(usize)) {
        let Stmt::Let { dst, .. } = self;
        if let Some(d) = dst {
            f(*d);
        }
    }
}

fn atom_operand(a: &Atom, f: &mut impl FnMut(usize)) {
    if let Atom::Reg(r) = a {
        f(*r);
    }
}

/// A straight-line run of STG statements ending in a terminator.
#[derive(Debug, Clone, PartialEq)]
pub struct ValueBlock {
    /// Statements executed in order.
    pub instrs: Vec<Stmt>,
    /// How the block ends.
    pub term: Term,
}

impl Default for ValueBlock {
    fn default() -> Self {
        ValueBlock {
            instrs: Vec::new(),
            term: Term::Halt,
        }
    }
}

/// Why a body produced no value.
///
/// ONE type for every way a computation can fail, so a caller cannot continue
/// past a failure by accident: the fault IS the return value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// `error msg` — the value track's only source-level bottom.
    User {
        /// The `String` the program passed to `error`.
        message: String,
    },
    /// A `case` reached no alternative (Haskell 2010 §3.17.3: it is an error).
    NonExhaustive,
    /// An M8 array position that was never written.
    ArrayHole,
    /// A body finished without producing a value.
    ///
    /// Only the synthetic array-hole fragment has type `Bottom`, so this is
    /// that fragment's bottom. A body that "produced no value" used to be a
    /// `User` fault with an English message; a variant says what happened
    /// without allocating a `String` in the RT path.
    NoValue,
    /// The pre-sized store ran out (call scratch, arena capacity).
    Exhausted {
        /// What ran out, for the diagnostic.
        what: &'static str,
    },
    /// `retry`: abandon the current transaction attempt.
    Retry,
    /// A value could not be materialized (a closure, primitive handle, or
    /// another runtime-only structure).
    NotMaterializable {
        /// What kind of value could not be materialized.
        what: &'static str,
    },
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::User { message } => write!(f, "{message}"),
            Fault::NonExhaustive => {
                write!(f, "match is non-exhaustive at runtime (no arm matched)")
            }
            Fault::ArrayHole => write!(f, "array: undefined array element"),
            Fault::NoValue => write!(f, "body produced no value"),
            Fault::Exhausted { what } => write!(f, "value-track resource exhausted: {what}"),
            Fault::Retry => write!(f, "retry"),
            Fault::NotMaterializable { what } => {
                write!(f, "value cannot be materialized: {what}")
            }
        }
    }
}

/// The Prelude-internal spelling of the value-track fault instruction
/// (`Op::Fault`).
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

/// The spelling that stands in for a dictionary slot being built RIGHT NOW.
///
/// A dictionary's row exists before its slots compile (`build_dict_descriptors`
/// pushes the row first), which is what lets a body dispatch through the
/// dictionary being built — GHC's `$fMonadIO` names itself. The METHOD does not
/// exist yet at that moment, so a re-entered method has nothing to call and no
/// inlining is possible either (that would expand the body forever — MEASURED
/// as a compiler stack overflow). It is therefore compiled to a call of THIS
/// name, which faults with the method it names: the same honest answer GHC
/// gives for a missing method, at the first call rather than at compile time.
pub const PENDING_SLOT_PRIMITIVE: &str = "__pending_slot";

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

/// The Prelude-internal spellings of the `Show` rendering kernels
/// ([`ValueBuiltinOp::ShowDouble`] and its siblings).
///
/// `show` is a Haskell 2010 Prelude CLASS METHOD (Report §6.3.3), and its
/// instances in the PRELUDE are ordinary definitions (`show x = __show_double
/// x`). The rendering itself must therefore sit under a spelling a program
/// cannot intercept, for the same reason as [`GCD_PRIMITIVE`]: the instance
/// bodies are inlined by name, so a program's own `show_double` would otherwise
/// answer `show (1.0 :: Double)`.
///
/// These names are NOT part of the language's surface. Before they were
/// kernels they were `builtin_sigs` entries — inserted into `TypeEnv` from Rust,
/// bypassing [`crate::types::ty::Module::exports`] — so `show_double` was
/// directly reachable from user code and could be redefined to answer the
/// Prelude's own instances. A kernel bound to an AST NODE has no name for a
/// later pass to substitute.
pub const SHOW_DOUBLE_PRIMITIVE: &str = "__show_double";
/// See [`SHOW_DOUBLE_PRIMITIVE`].
pub const SHOW_INT_PRIMITIVE: &str = "__show_int";
/// See [`SHOW_DOUBLE_PRIMITIVE`].
pub const SHOW_INTEGER_PRIMITIVE: &str = "__show_integer";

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

// There are NO `__unbox_int`/`__box_int`/`__unbox_double`/`__box_double`
// spellings. `Int` and `Double` are `data` with `I#`/`D#` constructors
// (`data Int = I# Int#`), so lifting and projecting are that CONSTRUCTOR and a
// PATTERN — exactly what GHC's Core shows (`f = \ (ds :: Int#) -> I# ds`).
//
// Keeping a second pair of names gave one concept two spellings, and because the
// runtime shares the word the conversion carried no work at all: it only
// restated a type. Haskell 2010 has no such functions and GHC spells the pair
// `I#` / `case n of { I# w -> w }`.

// ---- STG-like core IR: one statement form plus operation data ----

/// An unboxed literal atom: the existing `#`-typed representation
/// (`Int#`, `Double#`, `Char#`, `ByteArray#`) — the same payload the runtime
/// already carries in `Value::IntHash` / `Value::DoubleHash` /
/// `Value::CharHash` / `Value::Bytes`. Lifted values are `Rhs::Con` over
/// these atoms (`I#`, `D#`, `C#`, `IS`/`IP`/`IN`), so no parallel scalar
/// representation exists.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    /// `Int#` payload.
    Int(i64),
    /// `Double#` payload.
    Double(f64),
    /// `Char#` payload (code point).
    Char(u32),
    /// `ByteArray#` payload (big-endian magnitude bytes).
    Bytes(Vec<u8>),
}

/// An atom read by an STG statement: a local register or a literal.
#[derive(Debug, Clone, PartialEq)]
pub enum Atom {
    /// A value register.
    Reg(usize),
    /// A literal atom.
    Lit(Lit),
}

/// The computation of one `Stmt::Let`: where every operation is DATA (`Op`
/// plus its atoms) rather than a separate instruction variant.
#[derive(Debug, Clone, PartialEq)]
pub enum Rhs {
    /// A variable or literal atom.
    Atom(Atom),
    /// Constructor application: constructor tag plus field atoms.
    Con {
        /// Constructor index.
        tag: u32,
        /// Field atoms.
        fields: Vec<Atom>,
    },
    /// First-class closure (or thunk when `lazy`) over a fragment and its
    /// captured atoms.
    Closure {
        /// Fragment index into [`Ir::fragments`].
        fragment: u32,
        /// Captured atoms, in fragment-capture order.
        captures: Vec<Atom>,
        /// Whether this binding is SUSPENDED (a thunk) rather than an eager
        /// closure awaiting application.
        lazy: bool,
    },
    /// One primitive operation with its argument atoms.
    Prim {
        /// The operation kind.
        op: Op,
        /// Argument atoms in application order.
        args: Vec<Atom>,
    },
}

/// One alternative of a `Term::Case` pattern match.
#[derive(Debug, Clone, PartialEq)]
pub struct Alt {
    /// Constructor tag to match, or `None` for the wildcard/else arm.
    pub tag: Option<u32>,
    /// Target block of this alternative.
    pub target: usize,
}

/// The sole statement shape of the value track: bind one RHS result to a
/// local. `dst` is `None` for effect-only operations.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `let dst = rhs`.
    Let {
        /// Destination value register.
        dst: Option<usize>,
        /// The computation bound to `dst`.
        rhs: Rhs,
    },
}

/// The operation of a `Rhs::Prim`. Arithmetic/comparison/conversion are NOT a
/// separate instruction family here: they already exist as `ValueBuiltinOp`
/// primitives (the class-method instance bodies); everything else the old
/// `ValueInstr` variants encoded is represented as an operation kind.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Apply a first-class callable, unary or niladic.
    Apply {
        /// Whether the application is SUSPENDED (a thunk) rather than run now.
        lazy: bool,
    },
    /// Structural comparison (literal pattern tests).
    Compare(CmpOp),
    /// Whole-buffer foreign built-in call: callee atom, optional input atom.
    CallForeign,
    /// Create a built-in instance from the IR recipe at this index.
    CreateBuiltin(usize),
    /// Create a curried built-in VALUE for this primitive.
    CreateBuiltinCallable(crate::arena::PrimOp),
    /// Create a first-class builtin VALUE from `Ir::builtin_table[id]`: a
    /// callable that resolves its symbol in the unified builtin registry.
    BuiltinValue(u32),
    /// Read a named parameter by its IR declaration index.
    ReadParam(usize),
    /// Read a variable cell (capture index inside a fragment, register otherwise).
    ReadCell(usize),
    /// Write a value atom into an existing cell.
    WriteCell {
        /// Value register holding the cell ref.
        cell: usize,
    },
    /// Bind a fresh cell for a local variable.
    BindCell,
    /// Project one field of a constructor value.
    Project(usize),
    /// COW-mutate one field of a record.
    UpdateField {
        /// Field index.
        field: usize,
    },
    /// Unwrap a newtype to its inner value.
    Unwrap,
    /// Move an arena ref between registers.
    Move,
    /// Drop a value (RC--).
    Drop,
    /// Demand an atom to WHNF (temporary shim; removed once `Case`/`Apply`/
    /// strict primitives express forcing).
    Demand,
    /// `error msg` bottom: latches a fault from the message atom.
    Fault,
    /// `ValueSetError`: latch a runtime non-exhaustive match fault.
    SetError,
    /// `ValueArrayHoleFault`: latch the clean array-hole fault.
    ArrayHoleFault,
    /// Build a `[Char]` cons chain from host text.
    StringLit(String),
    /// Build an `Integer` sum from an exact `BigInt`.
    IntegerLit(Box<BigInt>),
    /// An opaque runtime handle constant.
    Opaque(u32),
    /// Allocate the empty lazy list (`Value::Nil`).
    Nil,
    /// Fill a whole buffer with a constant.
    BufferConst(f64),
    /// Unary element-wise buffer operation.
    BufferUn(UnOp),
    /// Binary element-wise buffer operation.
    BufferBin(BinArith),
    /// Fill a buffer with a scalar atom.
    BufferFill,
    /// One-pole buffer scan.
    BufferScan,
    /// A value-track built-in operation (collections, arithmetic/comparison/
    /// conversion primitives, arrays, show, …).
    Builtin(ValueBuiltinOp),
    /// A primitive effect operation (ST, STM, streams, IO).
    Effect(ValueEffectOp),
}

/// The control-flow terminator of a value block. There is NO `Return`
/// instruction: a body's result is the value the machine holds (the last
/// computed value, or the incoming argument for `\x -> x`), and returning is
/// a machine transition, not IR control flow.
#[derive(Debug, Clone, PartialEq)]
pub enum Term {
    /// Run the block with the given id.
    Jump(usize),
    /// Force the scrutinee to WHNF and branch on its constructor tag.
    Case {
        /// Scrutinee atom.
        scrut: Atom,
        /// Alternatives in order (the wildcard arm uses `tag: None`).
        alts: Vec<Alt>,
    },
    /// No successor: the body ends here.
    Halt,
}

// ---- end STG core IR types ----

/// Layout for value-track persistent storage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValueLayout {
    /// Number of arena slots pre-allocated for the whole program.
    pub capacity: usize,
    /// Ref-slot budget of the pre-allocated payload buffer pool (collection and
    /// record element buffers served by `Arena::take_buf`).
    pub buffer_budget: usize,
}

/// A compiled function body: a fragment of the value track.
///
/// The fragment's value instructions reference fragment-local registers
/// `0..num_value_regs`; the interpreter executes them against a temporary
/// register slice appended to the program's value register store, offsetting
/// each register field by a per-call base (the instructions are reused across
/// calls, so they are never rewritten).
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentIr {
    /// What this body IS: either a block graph to walk, or interpreter code
    /// that implements a class method.
    ///
    /// A body is not necessarily a language-level term. A primitive instance
    /// (`Num Int`, `Ord Double`, `Eq (List a)`) has no source equations — its
    /// methods are kernels — yet those methods are still CLOSURES a program can
    /// hold, partially apply and pass around (`let f = (+) in f 1 2`). Making
    /// the body a kind is what lets ONE callable shape serve both: the method is
    /// a fragment either way, and only the way its body runs differs.
    pub body: FragmentBody,
    /// The TYPE this body has.
    ///
    /// It is the source of truth for the body's SHAPE, which is why there is no
    /// `takes_arg` flag beside it: unary application (Haskell 2010 §4.3.3 makes
    /// `f a b` mean `(f a) b`) means a body either HAS an arrow at its head —
    /// and then exactly ONE argument — or has none. `Thunk(a, r)` is that
    /// arrow, and there is deliberately no n-ary form, so "how many arguments"
    /// is unrepresentable and "is there an argument" is a question about the
    /// type.
    ///
    /// A body that never returns has [`ValueTy::Bottom`]: the synthetic
    /// array-hole fragment is the one such body today.
    pub ty: crate::types::ty::ValueTy,
    /// Number of value registers (args + temps).
    pub num_value_regs: usize,
    // NO `result_reg`. A body's result is held by the machine walk,
    // because the walk that produces it RETURNS it. The field existed only
    // because the walker returned `()`, and every caller then read a register
    // number it had never been given.
    /// Number of env capture cells the call's temporary frame must hold
    /// (the lambda's free variables, one per env Record field). Drives the
    /// build-time arena capacity bound.
    pub num_capture_cells: usize,
}

/// Layout describing pre-allocated persistent storage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StateLayout {
    /// Reserved. Block-feedback slots are gone: `smooth` is now a single
    /// `ValueBufferScan` whose accumulator lives in the instruction's own loop,
    /// so the run no longer keeps per-site state between executions.
    pub _reserved: (),
}

/// A built-in CONSTRUCTION RECIPE, not a live instance.
///
/// The IR records WHAT to build where the program builds it; the instance
/// itself is created by execution ([`Op::CreateBuiltin`]), so a
/// call site the program never reaches creates nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinSpec {
    /// Registered built-in name.
    pub name: String,
    /// Folded constant params (the STRUCTURAL configuration, if any).
    pub params: Vec<f64>,
    /// Sample vs block.
    pub kind: BuiltinKind,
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
/// descriptors. The descriptor is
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
    ///
    /// It is NOT what tells two dictionaries apart: a derived instance is keyed
    /// by its head name, so `Show (Tuple2 Int Int)` and `Show (Tuple2 Int
    /// Bool)` share it. [`Self::id`] is the identity for that.
    pub ty_key: String,
    /// The FULL spelling of the type (`Tuple2 Int Int`), for diagnostics: two
    /// instantiations of one derived instance are two dictionaries under one
    /// `ty_key`, and only this tells them apart in a report.
    pub id: String,
    /// The ELEMENT dictionaries a slot's body may use, as `(class, id)` pairs —
    /// the instance's declared context applied to the type arguments.
    ///
    /// A slot IS a dictionary parameter (`$fShowList = \r [$dShow] … $dShow …`),
    /// so its body has exactly two dictionaries in scope: the ELEMENT's (this
    /// list) and its own ([`Self::class`] at [`Self::id`]). Both are reachable
    /// from here; the span-keyed evidence is not usable, because one AST is
    /// shared by every instantiation of a derived instance.
    pub elements: Vec<(String, String, crate::types::ty::ValueTy)>,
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

/// ONE top-level declaration: its name, its type, and its compiled BODY.
///
/// A program is a SET of these — every declaration in `module Main` gets one —
/// so a runner picks the declaration it wants by name instead of the compiler
/// deciding in advance. `main` is not special here: it is the declaration a
/// [`ProgramRunner`](crate::program_runner::ProgramRunner) selects, and its
/// `ty` is what tells that runner whether the entry is an `IO t` action.
#[derive(Debug, Clone, PartialEq)]
pub struct DeclIr {
    /// The declaration's source name.
    pub name: String,
    /// The declaration's inferred value type (the scheme's resolved type).
    ///
    /// The entry contract is expressed HERE, not in a purpose-built flag: a
    /// `ProgramRunner` accepts a declaration whose type is `IO t` (Haskell 2010
    /// §5.1 — `t` is free, and the payload is the region's result).
    pub ty: crate::types::ty::ValueTy,
    /// This declaration's compiled body, when it HAS one.
    ///
    /// The same [`FragmentIr`] a method body compiles to: a declaration's body
    /// and a method's body are the same kind of thing — a fragment of the value
    /// track — and differ only in WHERE the source came from. A lambda body is
    /// the third holder of the same struct.
    ///
    /// `Some` for a declaration that stands on its own: every free variable in
    /// its type is quantified by its own scheme, so its body lowers without a
    /// call site. `None` for one whose body exists only under a caller's
    /// context — a monomorphised class variable (`g :: Num a => a; g =
    /// fromInteger 5`) or recovered parameter shapes (`at1 = (! 1)`), which the
    /// type checker specializes per use site. Measured: both of those fail to
    /// lower alone ("cannot use class-constrained definition without applying
    /// it", "if branches must have the same type") while `f x = x * 2.0`,
    /// `g = 1.5` and a SIGNED `f :: Num b => b -> b` all succeed.
    ///
    /// A declaration without a body is still LISTED: the module's shape is
    /// `Ir::decls`, complete, and the caller can see that the name exists and
    /// what its type is. It simply is not an entry a runner may select.
    pub fragment: Option<FragmentIr>,
}

// `DeclTrack` used to exist beside [`FragmentIr`] and carried the same five
// facts under different names (`value_entry`/`entry`, `result_reg`/a one-element
// `Vec`), plus one that was not the IR's at all: `finished_in`, the block the
// LOWERER stopped on so it could resume. A declaration's body and a method's
// body are the same thing — a fragment of the value track — so they share the
// one struct. `finished_in` moved out of the IR entirely; only `lower.rs` keeps
// it, in the hand-off list it restores the lowerer from.

/// A complete lowered program.
///
/// `PartialEq` is deliberately absent: [`names`](Self::names) is a mutable
/// interning table, so two programs with identical code never compare equal
/// (a fresh table is empty until a name is asked for). Nothing compared `Ir`
/// before, and a "same program" question belongs to the IR it lowered, not to
/// the table that spells it.
/// One entry of the per-program BUILTIN TABLE: the symbol and metadata of a
/// builtin a fragment refers to by ID ([`Op::BuiltinValue`]).
///
/// The table is the IR's half of the unified builtin registry
/// ([`crate::backend::registry`]): the IR carries an index, the symbol is looked
/// up here, and the registry holds the implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinDesc {
    /// The canonical builtin symbol (`__add_int`, `map`, `runST`, …).
    pub symbol: String,
    /// How many arguments the entry consumes before it runs.
    pub arity: usize,
    /// Which capability class the entry belongs to.
    pub capabilities: crate::backend::registry::Capabilities,
}

#[derive(Debug, Clone)]
pub struct Ir {
    /// Which module this artifact IS.
    ///
    /// A declaration's provenance lives on the DECLARATION (`Decl::module`, all
    /// ten variants; `Decl::span`, all ten), and the IR used to drop it: neither
    /// [`DeclIr`] nor [`FragmentIr`] named an owner, so a fragment could not say
    /// whose body it was. Lowering therefore re-lowered every imported body into
    /// the IMPORTER's IR — measured, `show [1,2]` produced 6 fragments / 57
    /// instructions from the Prelude — and the only way to type those bodies was
    /// `value_ty_at`'s walk over the whole import tree (14 sites in `lower`).
    ///
    /// Naming the artifact is what lets a later module REFERENCE an import's IR
    /// instead of re-lowering it, and what makes `compile(m)` depend on its
    /// imports' artifacts alone.
    pub module: crate::types::ty::ModuleId,
    /// The name table behind every [`Symbol`](crate::types::symbol::Symbol) the
    /// declarations below carry.
    ///
    /// A compiled artefact OUTLIVES the [`TypedModule`](crate::types::infer::TypedModule)
    /// that produced it, and a `DeclIr`'s type (`main :: IO t`) is read after
    /// compilation — inside [`ProgramRunner`](crate::program_runner::ProgramRunner),
    /// which has no type environment. Carrying the table means a `Symbol` in the
    /// IR always has the table that issued it, with no global and no second
    /// lookup.
    pub names: crate::types::symbol::Interner,
    /// Persistent state layout.
    pub state: StateLayout,
    /// Built-in construction RECIPES, indexed by [`Op::CreateBuiltin`].
    pub builtins: Vec<BuiltinSpec>,
    /// The per-program BUILTIN TABLE, indexed by [`Op::BuiltinValue`].
    pub builtin_table: Vec<BuiltinDesc>,
    /// Named parameter definitions, indexed by [`Instr::ReadParam::idx`].
    pub params: Vec<ParamDef>,
    /// Every top-level declaration of `module Main`.
    ///
    /// Complete: a declaration whose body needs a call site's context is
    /// present with `track: None` (see [`DeclIr::track`]). A runner SELECTS
    /// from this list; nothing here is privileged.
    pub decls: Vec<DeclIr>,
    /// The names `module Main` exports, in declaration order.
    ///
    /// Haskell 2010 §5.1: `Main`'s export list is its `main` — the entry — and
    /// a header that omits it is an error (GHC 9.10.3 measure: `module Main
    /// (foo) where … main = …` is `The IO action 'main' is not exported by
    /// module 'Main'`). So this holds `main` when the module declares one, and
    /// the `ProgramRunner` is the reader that turns "is `main` exported?" into
    /// "is this program runnable?".
    pub exports: Vec<String>,
    /// Value-register slots the LARGEST track of this module needs.
    ///
    /// Sizing information only, and it names no frame: a register belongs to
    /// the body being executed (a declaration's track, or a fragment's call
    /// frame), so which slots are occupied is a run-time fact that
    /// [`exec_entry`](crate::backend::interp::exec_entry) reads from the track
    /// it selected. The value is the MAXIMUM over `decls` because any of them
    /// may be the one a runner picks, and the store must hold the largest.
    ///
    /// It used to be `lw.next_value_reg` after the lowering loop — the counter
    /// as left by whichever declaration was lowered LAST. With one declaration
    /// per program that was accidentally the maximum; with several it sized the
    /// store for the wrong body, so `main` declared after a five-slot `sum`
    /// received five slots of its own and wrote the rest into the call scratch.
    pub num_value_regs: usize,
    /// Compiled function bodies, indexed by [`Rhs::Closure`]'s
    /// `fragment` field and dispatched by [`Op::Apply`].
    /// Function bodies: fragments of the value track, dispatched by
    /// [`Op::Apply`]. Shared via `Arc` so a dispatch shares the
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
    /// Build-time page BUDGET for buffers.
    ///
    /// NOT a table length: a buffer page is taken by the constructor that builds
    /// the buffer, and `Value::Buffer(id)` names a page of the world's pool.
    /// This number only sizes the allocator handed to built-in factories, and it
    /// is derived from the program's value-register count, so it is deliberately
    /// GENEROUS rather than exact — no program carves this many pages.
    pub num_buffers: usize,
    /// The program's dictionary TABLE: one descriptor per `(class, type)` pair
    /// the program mentions plus each one's superclass closure, in
    /// **topological** order (a superclass index always names an earlier
    /// entry).
    ///
    /// A COMPILE-TIME table, not a runtime value: lowering reads it to choose a
    /// method's body (`dict_for` → slot → fragment), and nothing survives into
    /// the value track. A method is an ordinary function once this table has
    /// chosen it.
    ///
    /// Populated by lowering from
    /// [`TypedModule::dict_selections`](crate::types::infer::TypedModule::dict_selections)
    /// plus the superclass closure each mentioned class declares. Empty for a
    /// program that mentions no class.
    pub dicts: Vec<DictDesc>,
    /// Pairs the program mentions whose dictionary this stage cannot
    /// describe. Empty for the programs stage 2 supports; see [`DictGap`].
    pub dict_gaps: Vec<DictGap>,
}

impl FragmentIr {
    /// A body written in the language: one block graph.
    ///
    /// The ONE constructor for such a body. There are nine production sites
    /// that build one (the entry, a lambda, a partial application, two FFI
    /// arrows, the array-hole fragment, …) and every one of them supplies the
    /// same four facts; naming them once is what keeps `FragmentBody` from
    /// making each site longer than the field it replaces.
    pub fn blocks(
        value_blocks: Vec<ValueBlock>,
        ty: crate::types::ty::ValueTy,
        num_value_regs: usize,
        num_capture_cells: usize,
    ) -> Self {
        Self {
            body: FragmentBody::Blocks {
                value_blocks,
                entry: 0,
            },
            ty,
            num_value_regs,
            num_capture_cells,
        }
    }

    /// A body written in the language, entering at a block other than 0.
    pub fn blocks_from(
        value_blocks: Vec<ValueBlock>,
        entry: usize,
        ty: crate::types::ty::ValueTy,
        num_value_regs: usize,
        num_capture_cells: usize,
    ) -> Self {
        Self {
            body: FragmentBody::Blocks {
                value_blocks,
                entry,
            },
            ty,
            num_value_regs,
            num_capture_cells,
        }
    }

    /// The block graph, when this body is written in the language.
    ///
    /// EMPTY for a `Builtin` body: it has no blocks to walk, and returning an
    /// empty slice lets a caller's `run_blocks` produce "no result" rather than
    /// panicking on a body that is not meant to be walked. A caller that must
    /// distinguish them asks [`Self::builtin_op`].
    pub fn blocks_ref(&self) -> &[ValueBlock] {
        match &self.body {
            FragmentBody::Blocks { value_blocks, .. } => value_blocks,
            FragmentBody::Builtin { .. } => &[],
        }
    }

    /// The entry block index, when this body is written in the language.
    pub fn entry(&self) -> usize {
        match &self.body {
            FragmentBody::Blocks { entry, .. } => *entry,
            FragmentBody::Builtin { .. } => 0,
        }
    }

    /// The Rust primitive this body runs, when it is a `Builtin`.
    ///
    /// The ONE query that tells the two kinds apart at run time, so the
    /// executor asks this instead of matching on the enum in several places.
    pub fn builtin_op(&self) -> Option<crate::ir::ValueBuiltinOp> {
        match &self.body {
            FragmentBody::Builtin { op, .. } => Some(*op),
            FragmentBody::Blocks { .. } => None,
        }
    }
}

impl FragmentIr {
    /// The type a HAND-BUILT TEST fragment states.
    ///
    /// A test fragment exists to drive one instruction, so its static type is
    /// not what the test asserts — but `FragmentIr::ty` is not defaultable (a
    /// body's type is a fact about the body), so each site states one. `Double`
    /// is the honest choice: "a value, no arrow", which is what these bodies
    /// produce. Type-constructor id 5 is `Double` in the compiler's registry.
    #[cfg(test)]
    pub fn test_ty() -> crate::types::ty::ValueTy {
        crate::types::ty::ValueTy::Con(crate::types::symbol::Symbol::from_id(5), 1, Vec::new())
    }

    /// The type of a ONE-ARGUMENT test body: `Double -> Double`.
    #[cfg(test)]
    pub fn test_arrow_ty() -> crate::types::ty::ValueTy {
        Self::test_ty_with_arrow(1)
    }

    /// The type of a test body taking `n` arguments: an `n`-deep arrow nest
    /// over `Double`. Application is unary, so "n arguments" is "n arrows".
    #[cfg(test)]
    pub fn test_ty_with_arrow(n: usize) -> crate::types::ty::ValueTy {
        let mut t = Self::test_ty();
        for _ in 0..n {
            t = crate::types::ty::ValueTy::thunk(Self::test_ty(), t);
        }
        t
    }

    /// How many values this body is HANDED rather than producing.
    ///
    /// Read off the TYPE, not measured by walking instructions: `Thunk(a, r)`
    /// is an arrow, so the body takes exactly one argument, and a body takes at
    /// most one because application is unary (Haskell 2010 §4.3.3 — there is no
    /// n-ary `Thunk`). A body that never returns is [`ValueTy::Bottom`] and
    /// takes none.
    ///
    /// The type is the fact: the previous version computed "registers read but
    /// never written" over the whole body, which answered the same number by
    /// accident and would have disagreed the moment a parameter was consumed
    /// before a later read.
    /// The register a body's value lands in when it finishes, if it has one.
    ///
    /// A body FINISHES at `Halt`, and `Halt` carries no result, so the register
    /// comes from the body's SHAPE: the one register written and never read by
    /// an instruction — the value the walk hands back instead of consuming.
    /// `None` for a body that yields nothing (type [`ValueTy::Bottom`]).
    ///
    /// This is stated once, on the IR, instead of a field every construction site
    /// must remember: the old `result_reg` field was forgotten by four of the
    /// five places that build a fragment, and each silently produced no result.
    pub fn result_of_entry(&self) -> Option<usize> {
        if matches!(self.ty, crate::types::ty::ValueTy::Bottom) {
            return None;
        }
        let mut written = std::collections::BTreeSet::new();
        let mut read = std::collections::BTreeSet::new();
        for b in self.blocks_ref() {
            for i in &b.instrs {
                i.for_each_result(|r| {
                    written.insert(r);
                });
                i.for_each_operand(|r| {
                    read.insert(r);
                });
            }
        }
        let incoming = self.incoming_operand_count();
        written
            .difference(&read)
            .copied()
            .filter(|r| *r >= incoming)
            .max()
    }

    pub fn incoming_operand_count(&self) -> usize {
        match &self.ty {
            // Each leading arrow is one argument; the nest is unary per level,
            // so counting the arrows IS counting the arguments.
            crate::types::ty::ValueTy::Thunk(..) => 1,
            _ => 0,
        }
    }
}

impl Ir {
    /// Whether this program SUSPENDS any call, i.e. was lowered under the
    /// lazy (`Mode::Complete`) model.
    ///
    /// This is the question a memory policy must ask, not "which mode did the
    /// caller name": a program with no suspended call has no thunks, so it needs
    /// no room to keep them alive, whatever mode was requested. MEASURED on
    /// `main = do { return () }`: the IR carries no suspending instruction in
    /// strict mode and does in complete mode.
    ///
    /// The answer lives on the IR (not in a config) because it is a property of
    /// the CODE: two worlds seating the same `Ir` must reach the same conclusion.
    pub fn suspends_calls(&self) -> bool {
        let in_fragment = |f: &FragmentIr| {
            f.blocks_ref()
                .iter()
                .flat_map(|b| &b.instrs)
                .any(|s| s.is_suspended())
        };
        self.fragments.iter().any(|f| in_fragment(f))
            || self
                .decls
                .iter()
                .filter_map(|d| d.fragment.as_ref())
                .any(in_fragment)
    }

    /// The declaration named `name`, if `module Main` declares one.
    ///
    /// This is how a runner chooses its entry: the compiler no longer does.
    /// Nothing is special about `main` here — a `ProgramRunner` asks for it and
    /// a value evaluator asks for whatever probe the caller built.
    pub fn decl(&self, name: &str) -> Option<&DeclIr> {
        self.decls.iter().find(|d| d.name == name)
    }

    /// The declaration `name`, when it has a BODY (`Some`). A declaration
    /// whose body needs a call site's context is declared but not runnable.
    pub fn runnable(&self, name: &str) -> Option<(&DeclIr, &FragmentIr)> {
        let d = self.decl(name)?;
        d.fragment.as_ref().map(|f| (d, f))
    }

    /// The body a RUNNER drives when it is handed this module without naming a
    /// declaration: the FIRST export that has one.
    ///
    /// A module may export several declarations and each owns an independent
    /// body, so "the entry" is a per-caller question — [`Self::runnable`] is
    /// the exact form. This accessor exists for the callers that hold a module
    /// and want its primary body (tests inspecting instructions, the value
    /// surface whose module has exactly one export); it is a SELECTION over
    /// `decls`, not a separate stored field.
    pub fn entry_body(&self) -> Option<&FragmentIr> {
        self.exports
            .iter()
            .find_map(|name| self.runnable(name).map(|(_, f)| f))
    }

    /// Whether `name` appears in [`Self::exports`].
    pub fn is_exported(&self, name: &str) -> bool {
        self.exports.iter().any(|e| e == name)
    }
}

#[cfg(test)]
mod stg_core_tests {
    use super::*;

    #[test]
    fn stg_core_constructs() {
        let s = Stmt::Let {
            dst: Some(1),
            rhs: Rhs::Prim {
                op: Op::Builtin(ValueBuiltinOp::AddInt),
                args: vec![Atom::Reg(0), Atom::Lit(Lit::Int(1))],
            },
        };
        let t = Term::Case {
            scrut: Atom::Reg(1),
            alts: vec![Alt {
                tag: Some(0),
                target: 2,
            }],
        };
        let _ = (s, t, Op::Builtin(ValueBuiltinOp::EqInt));
    }
}

#[cfg(test)]
mod value_ir_tests {
    use super::*;

    #[test]
    fn value_layout_is_defaultable() {
        let l = ValueLayout::default();
        assert_eq!(l.capacity, 0);
        assert_eq!(l.buffer_budget, 0);
    }

    #[test]
    fn lazy_closure_and_force_atoms_exist() {
        let closure = Stmt::Let {
            dst: Some(0),
            rhs: Rhs::Closure {
                fragment: 2,
                captures: Vec::new(),
                lazy: false,
            },
        };
        let force = Stmt::Let {
            dst: Some(1),
            rhs: Rhs::Prim {
                op: Op::Demand,
                args: vec![Atom::Reg(0)],
            },
        };
        let _ = (closure, force);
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
            ValueBuiltinOp::Head,
            ValueBuiltinOp::Tail,
            ValueBuiltinOp::Length,
            ValueBuiltinOp::Map,
            ValueBuiltinOp::Filter,
            ValueBuiltinOp::ListEmpty,
            ValueBuiltinOp::ConcatMap,
            ValueBuiltinOp::AppendList,
            ValueBuiltinOp::ConcatString,
            ValueBuiltinOp::ShowDouble,
            ValueBuiltinOp::ShowInt,
            ValueBuiltinOp::ShowInteger,
            ValueBuiltinOp::IntegerTag,
            ValueBuiltinOp::IntegerMagnitudeBytes,
            ValueBuiltinOp::Fault,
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
            ValueBuiltinOp::NegateInt,
            ValueBuiltinOp::NegateInteger,
            ValueBuiltinOp::NegateDouble,
            ValueBuiltinOp::AbsInt,
            ValueBuiltinOp::AbsInteger,
            ValueBuiltinOp::AbsDouble,
            ValueBuiltinOp::SignumInt,
            ValueBuiltinOp::SignumInteger,
            ValueBuiltinOp::SignumDouble,
            ValueBuiltinOp::NegateBuffer,
            ValueBuiltinOp::AbsBuffer,
            ValueBuiltinOp::SignumBuffer,
            ValueBuiltinOp::RecipDouble,
            ValueBuiltinOp::RecipBuffer,
            ValueBuiltinOp::AddInt,
            ValueBuiltinOp::AddInteger,
            ValueBuiltinOp::AddDouble,
            ValueBuiltinOp::SubInt,
            ValueBuiltinOp::SubInteger,
            ValueBuiltinOp::SubDouble,
            ValueBuiltinOp::MulInt,
            ValueBuiltinOp::MulInteger,
            ValueBuiltinOp::MulDouble,
            ValueBuiltinOp::DivDouble,
            ValueBuiltinOp::FromIntegerInt,
            ValueBuiltinOp::FromIntegerInteger,
            ValueBuiltinOp::FromIntegerDouble,
            ValueBuiltinOp::FromRationalDouble,
            ValueBuiltinOp::FromIntegerBuffer,
            ValueBuiltinOp::FromRationalBuffer,
            ValueBuiltinOp::AddBuffer,
            ValueBuiltinOp::SubBuffer,
            ValueBuiltinOp::MulBuffer,
            ValueBuiltinOp::DivBuffer,
        ];
        // 36, not 42: `InsertMap`, `Lookup`, `Member`, `InsertSet`, `MapEmpty`
        // and `SetEmpty` are gone with `Map`/`Set`, which Haskell 2010 §6.3 does
        // not declare. The count is pinned so the removal cannot be undone by
        // accident — an operation comes back only with a test that says why.
        // 35: `Nil` (the `list` primitive) is gone with the extension.
        // 67, from 61: SIX buffer operations — the four ring operations plus
        // the two conversions. A block is not a number: its `fromInteger` FILLS
        // the block with a scalar, so it cannot share the scalar conversion.
        //
        // 61, from 57: FOUR conversions — `fromInteger` per target track and
        // `fromRational` for `Double`. They were reachable only through the
        // kernel instructions; a method with a BODY calls a named operation.
        //
        // 57, from 47: TEN binary operations — `+`/`-`/`*` on each scalar
        // track and `Double`'s `/`. They are the BODIES of `Num`'s methods:
        // `(+) x y = __add_int x y` is what replaces the empty
        // `instance Num Int where { }`, and the declaration is what names the
        // track (`Int` and `Integer` share a runtime shape).
        //
        // 47, from 45: `recip` gets the same per-type treatment as
        // `negate`/`abs`/`signum` (`RecipDouble`, `RecipBuffer`), because the
        // result type is the SIGNATURE's and a block's is not a `Double`.
        //
        // 45, from 42: THREE buffer operations arrive with the nine scalar ones
        // (`NegateBuffer`/`AbsBuffer`/`SignumBuffer`) — a buffer is a whole
        // block and has no scalar payload reader.
        //
        // 42, from 39: THREE operations arrive with the reserved primitives and
        // the Ratio normalisation (`IntegerTag`, `IntegerMagnitudeBytes`,
        // `Fault`). They are the REPRESENTATION access the deleted
        // `Expr::Kernel` nodes used to hide: a `Decl::Builtin` names its
        // operation, so the operation must exist as an operation.
        //
        // `IntegerToBytes`/`IntegerFromBytes` are DELETED, not counted: no
        // lowering ever emitted them, no prelude text called them, and their
        // only consumer was a test that wanted a `ByteArray#` to hand to
        // `IP`/`IN`. A program cannot MINT an unlifted value, and it does not
        // need to: the literal path constructs `IP`/`IN` itself
        // (`Lowerer::emit_integer_constructor`), which is what that test now
        // checks through the arena.
        //
        // 39, from 35: NINE operations arrive and FOUR leave.
        //
        //   +9  `Negate`/`Abs`/`Signum` became one operation per REPRESENTATION
        //       (`Int`, `Integer`, `Double`). A shared arm would have to guess
        //       the numeric track from the payload, and it cannot: measured on
        //       GHC 9.10.3, `a = I# 42#` and `b = IS 42#` are the same tag over
        //       the same `Int#` payload, so only the NAME can say whether the
        //       result wraps or stays exact.
        //
        //   -4  `ShowBool`, `ShowChar`, `ShowList`, `ShowString`. Every one is
        //       EXPRESSIBLE, so each became a prelude declaration: a Bool is its
        //       constructor spelling (§6.3.3), a character's rendering is a `case`
        //       over the §2.6 escapes, and the list structure is the class
        //       default `showList`. Measured against GHC 9.10.3, byte-identical.
        //
        // The count is pinned so neither direction can happen by accident.
        //
        // `Fold` was here and is GONE: `foldl` is the `Foldable` class method
        // (§4.3.1), so its body is the instance's, not a Rust kernel. A
        // built-in fold made `foldl` over `Maybe`/`Tuple2` unreachable — the
        // kernel's signature names a LIST — and shadowed the method at every
        // call site. The remaining 66 are the operations that have no
        // language-level body.
        assert_eq!(ops.len(), 66);
    }
}
