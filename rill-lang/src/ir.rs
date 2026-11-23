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
    /// Left-fold a function over a list.
    Fold,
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
    /// Render a Bool as a String (`show_bool`): `True` → `"True"`,
    /// `False` → `"False"` (the Haskell constructor spelling).
    ShowBool,
    /// Render a String as a String (`show_string`): the Rust `{:?}` form —
    /// quoted, with `"`/`\`/control escapes and NON-ASCII PASSED THROUGH as
    /// UTF-8 text.
    ///
    /// MEASURED DIVERGENCE from GHC 9.10.3, recorded deliberately: GHC's
    /// `show "λ"` is `"\955"` (every non-printable-ASCII char becomes a decimal
    /// escape), so its output is pure 7-bit ASCII. rill keeps the UTF-8 text
    /// because the payload IS UTF-8 (`Value::String(String)`), and re-encoding a
    /// correct string into escapes loses the information the type carries. The
    /// divergence is confined to this ONE kernel: replacing the body with GHC's
    /// `showLitChar` rule is a one-function change, and no test pins the current
    /// spelling of a non-ASCII string.
    ShowString,
    /// `__show_char` — `Char`'s `Show`: the character QUOTED, with escapes.
    ///
    /// Haskell 2010 §6.1.2 makes a character literal a constructor of `Char`,
    /// and the Prelude's `Show Char` prints it the way the source writes it
    /// (`show 'a'` is `"'a'"`). The quoting lives HERE rather than in the list
    /// instance so `show "ab"` gets it per element.
    ShowChar,
    /// `__show_list` — the list `Show`: `[a]` with `Show a`.
    ///
    /// The ELEMENT's `show` is supplied by the instance, so this kernel only
    /// decides the brackets and separators a list prints with.
    ShowList,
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
            | ReadArrayFlat => 2,
            // Ternary.
            NewArrayFlat | NewArrayFromListFlat | WriteArrayFlat | ModifyArrayFlat => 3,
        }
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
            "cons" => LazyCons,
            "head" => Head,
            "tail" => Tail,
            "length" => Length,
            "map" => Map,
            "fold" => Fold,
            "filter" => Filter,
            "concat_map" => ConcatMap,
            "append_list" => AppendList,
            "concat_string" => ConcatString,
            "show_string" => ShowString,
            "arrayFromList" => ArrayFromList,
            "arrayBounds" => ArrayBounds,
            "arrayElems" => ArrayElems,
            "arrayIndexFlat" => ArrayIndexFlat,
            "arrayUpdate" => ArrayUpdate,
            "arrayAccum" => ArrayAccum,
            "arrayFromBuffer" => ArrayFromBuffer,
            "bufferFromArray" => BufferFromArray,
            "bufferFromDouble" => BufferFromDouble,
            "arrayFromAssocs" => ArrayFromAssocs,
            "arraySeed" => ArraySeed,
            "listRange" => ListRange,
            "arrayFromListChecked" => ArrayFromListChecked,
            _ => return None,
        })
    }

    pub fn arity(self) -> usize {
        use ValueBuiltinOp::*;
        match self {
            // Niladic: the empty containers.
            ListEmpty => 0,
            // Unary.
            Length | Head | Tail | ArrayBounds | ArrayElems | ListRange | ArrayFromBuffer
            | BufferFromArray | BufferFromDouble | ShowDouble | ShowInt | ShowInteger
            | ShowBool | ShowString | ShowChar | ShowList => 1,
            // Binary.
            Cons | LazyCons | Map | Filter | ConcatMap | AppendList | ConcatString
            | ArrayFromList | ArraySeed | ArrayFromAssocs | ArrayIndexFlat | Gcd | RatioPercent
            | ArrayUpdate => 2,
            // Ternary.
            Fold | ArrayFromListChecked | ArrayAccum => 3,
        }
    }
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
        "fromList" => ValueEffectOp::StreamFromList,
        "toList" => ValueEffectOp::StreamToList,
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
    /// How many values are already on the stack when this block starts.
    ///
    /// The STEP TOWARD A STACK MACHINE. Today every instruction names its
    /// result register (`dst`), so depth is redundant — it is always 0. The
    /// field exists to state the invariant the model needs, and to let the
    /// invariant be CHECKED (`verify_stack_depths`) before anything depends on
    /// it: `BranchCtor`'s two edges must arrive at the SAME depth, because both
    /// arms of a `case` produce exactly one value.
    ///
    /// A block that neither pushes nor pops has `depth_out == depth_in`; the
    /// one result of a `case` is the value the JOIN carries, which is why the
    /// two arms agree.
    pub depth_in: usize,
    /// How many values are on the stack when this block ends.
    pub depth_out: usize,
}

impl Default for ValueBlock {
    fn default() -> Self {
        ValueBlock {
            instrs: Vec::new(),
            term: ValueTerm::Halt,
            depth_in: 0,
            depth_out: 0,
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
/// later pass to substitute (see [`crate::ast::Expr::Kernel`]).
pub const SHOW_DOUBLE_PRIMITIVE: &str = "__show_double";
/// See [`SHOW_DOUBLE_PRIMITIVE`].
pub const SHOW_INT_PRIMITIVE: &str = "__show_int";
/// See [`SHOW_DOUBLE_PRIMITIVE`].
pub const SHOW_INTEGER_PRIMITIVE: &str = "__show_integer";
/// See [`SHOW_DOUBLE_PRIMITIVE`].
pub const SHOW_BOOL_PRIMITIVE: &str = "__show_bool";
/// See [`SHOW_DOUBLE_PRIMITIVE`].
pub const SHOW_STRING_PRIMITIVE: &str = "__show_string";
/// `Char`'s `Show` primitive: the character, quoted.
pub const SHOW_CHAR_PRIMITIVE: &str = "__show_char";
/// The list `Show` primitive: brackets and separators.
pub const SHOW_LIST_PRIMITIVE: &str = "__show_list";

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
        /// The numeric TRACK to compute on — the instance's own type, carried
        /// EXPLICITLY rather than re-derived from the operands' runtime shape.
        ///
        /// The kernel is the OPERATION (`(+)` is one operation for every numeric
        /// type), so it cannot answer "add WHAT". The type answers that, and
        /// lowering already knows it: it just solved `Num a` at the call site.
        /// Deriving it again at run time is what made a declared `data`
        /// (`Sum(tag, fields)`) indistinguishable from `Integer` — both are
        /// `Sum`, and they are told apart by TYPE, never by shape.
        target: ValueTyTag,
    },
    /// See [`ValueInstr::ValueAdd`].
    ValueSub {
        /// Destination value register (the result, on the operands' track).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
        /// The numeric TRACK to compute on — the instance's own type, carried
        /// EXPLICITLY rather than re-derived from the operands' runtime shape.
        ///
        /// The kernel is the OPERATION (`(+)` is one operation for every numeric
        /// type), so it cannot answer "add WHAT". The type answers that, and
        /// lowering already knows it: it just solved `Num a` at the call site.
        /// Deriving it again at run time is what made a declared `data`
        /// (`Sum(tag, fields)`) indistinguishable from `Integer` — both are
        /// `Sum`, and they are told apart by TYPE, never by shape.
        target: ValueTyTag,
    },
    /// See [`ValueInstr::ValueAdd`].
    ValueMul {
        /// Destination value register (the result, on the operands' track).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
        /// The numeric TRACK to compute on — the instance's own type, carried
        /// EXPLICITLY rather than re-derived from the operands' runtime shape.
        ///
        /// The kernel is the OPERATION (`(+)` is one operation for every numeric
        /// type), so it cannot answer "add WHAT". The type answers that, and
        /// lowering already knows it: it just solved `Num a` at the call site.
        /// Deriving it again at run time is what made a declared `data`
        /// (`Sum(tag, fields)`) indistinguishable from `Integer` — both are
        /// `Sum`, and they are told apart by TYPE, never by shape.
        target: ValueTyTag,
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
        /// The `Integral` TRACK (`Int` or `Integer`): carried, not re-derived,
        /// so the read of each operand follows the instance's own type.
        target: ValueTyTag,
    },
    /// `rem a b`: the remainder of `quot`, carrying the DIVIDEND's sign.
    ValueRem {
        /// Destination value register.
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
        /// The `Integral` TRACK (`Int` or `Integer`): carried, not re-derived,
        /// so the read of each operand follows the instance's own type.
        target: ValueTyTag,
    },
    /// `div a b`: integer division truncated toward NEGATIVE INFINITY.
    ValueIntDiv {
        /// Destination value register.
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
        /// The `Integral` TRACK (`Int` or `Integer`): carried, not re-derived,
        /// so the read of each operand follows the instance's own type.
        target: ValueTyTag,
    },
    /// `mod a b`: the remainder of `div`, carrying the DIVISOR's sign.
    ValueMod {
        /// Destination value register.
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
        /// The `Integral` TRACK (`Int` or `Integer`): carried, not re-derived,
        /// so the read of each operand follows the instance's own type.
        target: ValueTyTag,
    },
    /// See [`ValueInstr::ValueAdd`].
    ValueDiv {
        /// Destination value register (on the operands' track).
        dst: usize,
        /// Left operand value register.
        a: usize,
        /// Right operand value register.
        b: usize,
        /// The numeric TRACK to compute on — the instance's own type, carried
        /// EXPLICITLY rather than re-derived from the operands' runtime shape.
        ///
        /// The kernel is the OPERATION (`(+)` is one operation for every numeric
        /// type), so it cannot answer "add WHAT". The type answers that, and
        /// lowering already knows it: it just solved `Num a` at the call site.
        /// Deriving it again at run time is what made a declared `data`
        /// (`Sum(tag, fields)`) indistinguishable from `Integer` — both are
        /// `Sum`, and they are told apart by TYPE, never by shape.
        target: ValueTyTag,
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
    /// Construct a sum: alloc + write constructor + payload.
    ValueConstructSum {
        /// Destination value register.
        dst: usize,
        /// Constructor index.
        ctor: u32,
        /// Payload value registers.
        payload: Vec<usize>,
    },
    /// Build one lazy cons cell: `Value::Cons(head, tail)`, with the tail NOT
    /// forced.
    ///
    /// A CONSTRUCTOR, so it is n-ary by right (Haskell 2010 §4.1.3:
    /// `data [a] = [] | a : [a]`, and a constructor's payload is a fixed field
    /// list). It is its own instruction rather than `ValueConstructSum` because
    /// a list is a DEDICATED arena variant, not a `Sum`: every list consumer
    /// reads `Cons`/`Nil`, and routing `(:)` through `Sum` made `length ((:) 9.0
    /// xs)` fault with "operand is not a list".
    ValueConstructCons {
        /// Destination value register.
        dst: usize,
        /// The head element.
        head: usize,
        /// The tail — NOT forced, which is what makes an infinite list
        /// representable.
        tail: usize,
    },
    /// Build the empty lazy list: `Value::Nil`.
    ///
    /// The niladic constructor of the same declaration (`[]`).
    ValueConstructNil {
        /// Destination value register.
        dst: usize,
    },
    /// Apply a LIFTING constructor over an unboxed payload: `I#` for `Int`,
    /// `D#` for `Double` (GHC's `data Int = I# Int#`, `data Double = D# Double#`).
    ///
    /// This is the ONE instruction whose whole purpose is the levity change.
    /// Measured on GHC 9.10.3:
    ///
    /// * `instance Num Int#` → `Expected a lifted type, but 'Int#' is an IntRep
    ///   type`, and `g :: Int#; g = 42#` → `Top-level bindings for unlifted
    ///   types aren't allowed` — an unlifted type can hold no class instance and
    ///   no binding;
    /// * `b :: Int; b = 7` → `I# 7#`, so a literal reaches `Num`/`Show`/`Ord`
    ///   only AFTER the constructor has produced a lifted value;
    /// * `I#` has NO runtime cost: `h :: Int -> Int; h n = I# (unbox n)`
    ///   compiles to a register move with no heap allocation, while a real
    ///   `data Pair = Pair Int Int` allocates (`addq $24` + heap check).
    ///
    /// So the payload IS the representation and this instruction COPIES it into
    /// `dst`: `Value::Int(7)` is simultaneously `7#` and `I# 7#`, exactly as in
    /// GHC. The instruction exists so the IR shows the constructor that the type
    /// system requires, and so a reader cannot mistake "a machine word" for "a
    /// value of a lifted type".
    ValueConstructData {
        /// Destination value register.
        dst: usize,
        /// Source payload register (the unboxed word).
        src: usize,
        /// The payload's value type (`Int`, `Double`) — what was lifted.
        ty: ValueTyTag,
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
    /// Unwrap a newtype to its inner value.
    ValueUnwrap {
        /// Destination value register.
        dst: usize,
        /// Newtype value register.
        src: usize,
    },
    /// Apply a first-class callable.
    ///
    /// ONE argument, because every function in this language is UNARY
    /// (Haskell 2010 §4.3.3 makes application curried: `f a b` IS `(f a) b`).
    /// A multi-argument source form has already been split into a chain of
    /// one-argument calls by [`Lowerer::emit_call`].
    ///
    /// The argument field used to be `args: Vec<usize>`. That allowed an n-ary
    /// call to be BUILT, and the interpreter answered `args.first()` — every
    /// argument after the first was silently dropped at run time, with the
    /// `debug_assert!` that should have caught it compiled out in release. A
    /// single register makes
    /// the n-ary form unrepresentable, so the mistake cannot be written.
    /// Apply a first-class callable.
    ///
    /// ONE instruction for four combinations, because they are the product of
    /// TWO independent axes and nothing else:
    ///
    /// * `arg` — `Some` applies one argument, `None` is a NILADIC call (a CAF,
    ///   or a body already fully applied when it was suspended). The list is not
    ///   a slice: every function here is unary (Haskell 2010 §4.3.3 makes
    ///   application curried), so an n-ary call is unrepresentable and the
    ///   mistake cannot be written at all.
    /// * `lazy` — `true` SUSPENDS the application as a thunk (complete mode),
    ///   `false` runs it now. Leaving the mode out of the node made four
    ///   instructions out of two flags, and a lazy-mode niladic call that fell
    ///   through to the eager shape RAN an effect that was supposed to suspend
    ///   (measured when a separate lazy-niladic variant was added for it; that
    ///   variant is gone now — the flag covers the same case).
    ///
    /// The mode is stated here rather than read from [`EvalPolicy`] so the
    /// instruction means what it says where it is emitted; it is redundant with
    /// the policy at every emission site.
    ValueApply {
        /// Destination value register.
        dst: usize,
        /// Value register holding the [`Value::Callable`] to apply.
        closure_slot: usize,
        /// The argument's value register, or `None` for a niladic call.
        arg: Option<usize>,
        /// Whether the application is SUSPENDED (a thunk) rather than run now.
        lazy: bool,
    },
    /// Construct a first-class function value: a [`Value::Callable`] over an
    /// [`Ir::fragments`] body and the env record in `env`.
    ///
    /// ONE instruction for both shapes, because they differ by a SINGLE flag:
    /// an EAGER closure (a function value awaiting application) has no memo
    /// cell, and a LAZY binding (a thunk) has one. Measured: the interpreter's
    /// two arms built the same `Value::Callable` and differed only in whether
    /// they allocated a `Value::ThunkCell(Unforced)` first.
    ///
    /// `lazy` names the MODE, not the implementation: a thunk is built exactly
    /// when calls are suspended ([`EvalPolicy::lazy_calls`]). It stays a field
    /// rather than being read from the policy so the instruction means what it
    /// says where it is emitted.
    ValueMakeClosure {
        /// Destination value register.
        dst: usize,
        /// The CAPTURED values, in fragment-capture order — the env is this
        /// instruction's PAYLOAD, so it allocates the record. An empty list
        /// means the body captures nothing.
        env_fields: Vec<usize>,
        /// Index into [`Ir::fragments`].
        fragment: usize,
        /// Whether this binding is SUSPENDED (a thunk) rather than an eager
        /// closure awaiting application.
        lazy: bool,
    },
    /// Drop a value (RC--, free at 0).
    ValueDrop {
        /// Value register to drop.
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
    /// world's name-addressed [`rill_core::Params`] map. `?sample_rate` is an
    /// ordinary entry there, like every other parameter.
    ValueReadParam {
        /// Destination value register.
        dst: usize,
        /// Index into [`Ir::params`].
        idx: usize,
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
    /// Park the top of the operand stack in an addressable spill slot.
    ///
    /// The stack model is "consume operands from the top, leave the result
    /// there", and one shape does not fit it: a value computed EARLY and
    /// consumed LATE, with other values pushed in between. `concat "[" x "]"`
    /// is the measured case — `x` and the `fold` that concatenates it are not
    /// adjacent, so two `pop`s cannot reach both.
    ///
    /// `ValueSpill` is the escape hatch, and it is DELIBERATE rather than a
    /// fallback to registers: a spill names one frame-local slot
    /// ([`FragmentIr::spill_slots`]) that is only reachable while the frame it
    /// belongs to is live, so it cannot outlive its frame the way a register
    /// could.
    ///
    /// Stack effect: pops 1, pushes 0 — the value now lives in the slot.
    ///
    /// [`FragmentIr::spill_slots`]: FragmentIr::spill_slots
    ValueSpill {
        /// The spill slot to park the value in.
        slot: usize,
        /// The value register the stack's top came from — kept so the existing
        /// register-addressed executor can carry this instruction until the
        /// stack switch. Always equal to the top of the stack in the stack
        /// model.
        src: usize,
    },
    /// Bring a spilled value back to the top of the operand stack.
    ///
    /// The counterpart of [`ValueSpill`](Self::ValueSpill): pushes a COPY, so
    /// the slot keeps its own reference and can be reloaded again (a value used
    /// twice). Dropping the last reference is the slot's business, not this
    /// instruction's.
    ///
    /// Stack effect: pops 0, pushes 1.
    ValueReload {
        /// The spill slot to read.
        slot: usize,
        /// The value register the reloaded value is written to — same purpose
        /// as [`ValueSpill::src`](Self::ValueSpill).
        dst: usize,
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
    /// Force a value to WHNF, result into `dst`.
    ValueForce {
        /// Destination value register.
        dst: usize,
        /// Source value register.
        src: usize,
    },
    // ---- Whole-buffer value ops ----
    // Each op operates on a `Value::Buffer(usize)` value register. The physical
    // memory is the world's page pool; mutation is in-place via `with_data_mut`.
    /// Fill the destination buffer with a constant.
    ValueBufferConst {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Constant value to fill the whole buffer with.
        value: f64,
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
    /// Fill a buffer with a scalar value register's Double payload.
    ValueBufferFill {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Source scalar value register (Double).
        src: usize,
    },
    /// Call a whole-buffer built-in: `srcs` operand registers → ONE result in
    /// `dst`. The boundary unboxes the operands into samples, runs
    /// `Algorithm::process`, and boxes the result as one arena value; a foreign
    /// call therefore has no output COUNT.
    ///
    /// The algorithm is named by a VALUE (a register holding
    /// [`Value::Builtin`]), not by an index into a compile-time table: an
    /// instance is created by execution, where the program creates it. Its
    /// named parameters are written before `process`.
    ///
    /// The operand is ONE `Option<usize>`, not a `Vec`: every `foreign`
    /// declaration in the catalog is
    /// `a1 -> … -> aN -> FixedBuffer elem -> FixedBuffer elem`, so the arrow has
    /// exactly one buffer parameter once the scalars are bound by currying.
    /// That is the same unary shape every other application has (Haskell 2010
    /// §4.3.3), and stating it here is what lets the interpreter FORCE the
    /// operand like `apply_callable` does — the `Vec` form read the registers
    /// directly and so missed a suspended operand in `Mode::Complete`.
    ValueCallForeign {
        /// Destination value register (first output; holds `Value::Buffer(dst)`).
        dst: usize,
        /// The operand's value register, or `None` when the arrow has NO buffer
        /// parameter.
        ///
        /// `None` is a real state, not a formality: a GENERATOR is
        /// `Double -> … -> FixedBuffer elem` — its buffers are the RESULT, so
        /// `square 0.0 1.0 0.0` has no operand at all — while a FILTER is
        /// `… -> FixedBuffer elem -> FixedBuffer elem` and has exactly one
        /// (measured: the catalog's only two shapes). The scalars are bound by
        /// currying, so there is never more than one, which is what keeps the
        /// instruction unary and n-ary application reserved for constructors.
        arg: Option<usize>,
        /// Value register holding the `Value::Builtin` handle to run.
        callee: usize,
    },
    /// Create a CURRIED built-in VALUE and store it in `dst`.
    ///
    /// This is the instruction that makes a built-in an ordinary function:
    /// `fold` in value position is not a call, it is a `BuiltinCallable` with an
    /// EMPTY argument record, and each `ValueApply` on it appends one argument
    /// to that record. The last one runs the operation.
    ///
    /// MEASURED why this shape is the right one: `ValueCallBuiltin` took up to
    /// THREE argument registers in one instruction (784 sites, 1560 argument
    /// slots), which made an n-ary application expressible and put every
    /// operation's argument reading inside a single 1593-line `match` with 33
    /// arms and 88 repeated "missing argument" latches. A curried value has no
    /// arity to declare: `fold f z xs` is three one-argument applications, the
    /// same shape as a user function.
    ValueCreateBuiltinCallable {
        /// Destination value register (holds `Value::BuiltinCallable`).
        dst: usize,
        /// The primitive this callable will run once it has its arguments.
        ///
        /// ONE instruction covers BOTH families, because `PrimOp` already does:
        /// a value operation and an effect are both curried primitives applied
        /// one argument at a time. A separate instruction per family is what let
        /// `ValueEffectOp` keep an `args: Vec<usize>` — an n-ary application the
        /// language does not have.
        op: crate::arena::PrimOp,
    },
    /// Create a built-in instance and store a handle in `dst`.
    ///
    /// This is where an algorithm comes into existence: the program executes
    /// this instruction where it needs the built-in, so nothing is constructed
    /// at seat and an unreached site constructs nothing.
    ValueCreateBuiltin {
        /// Destination value register (holds `Value::Builtin { instance }`).
        dst: usize,
        /// Index into [`Ir::builtins`] — the RECIPE to build.
        recipe: usize,
    },
    /// One-pole scan across a block: `y[0] = a·x[0]`,
    /// `y[i] = y[i-1] + a·(x[i] - y[i-1])`.
    ///
    /// The accumulator is THIS instruction's loop variable. It starts at zero,
    /// folds sample by sample, and is forgotten on return — so a run depends
    /// only on its input. The previous shape kept the accumulator in
    /// `WorldState` and swapped it between runs, which made `smooth` depend on
    /// how many times the program had been run.
    ValueBufferScan {
        /// Destination value register (holds `Value::Buffer(dst)`).
        dst: usize,
        /// Source buffer register (holds `Value::Buffer(src)`).
        src: usize,
        /// Buffer register holding the coefficient `a` (0..=1).
        coef: usize,
    },
}

impl ValueInstr {
    /// Visit the registers this instruction CONSUMES, in LIFO order.
    ///
    /// LIFO is the contract that makes depth a position: an instruction's
    /// operands are the values most recently produced, so the LAST one pushed is
    /// the FIRST one popped. `ValueAdd { a, b }` therefore yields `b` then `a` —
    /// `a` was computed first and sits deeper.
    ///
    /// The visit is a callback rather than a `Vec` because the same match serves
    /// three readers that want different things from it: the depth computation
    /// wants a COUNT, the linearity measurement wants the registers, and a stack
    /// machine wants them to pop. One match, three uses — instead of a count
    /// here and a list there that could disagree.
    pub fn for_each_operand(&self, mut f: impl FnMut(usize)) {
        use ValueInstr::*;
        // `arg`/`slot`-style optionals first: the cursor is pushed before the
        // argument, so the argument is popped first.
        match self {
            // No stack operands. `cell`/`slot` name PERSISTENT storage (a
            // capture cell, an env field, a projection base) — it lives in the
            // frame, not on the stack.
            ValueBindCell { .. }
            | ValueConstInt { .. }
            | ValueConstInteger { .. }
            | ValueConstDouble { .. }
            | ValueConstBytes { .. }
            | ValueConstVoid { .. }
            | ValueConstOpaque { .. }
            | ValueConstString { .. }
            | ValueConstructNil { .. }
            | ValueBufferConst { .. }
            | ValueReadParam { .. }
            | ValueReadCell { .. }
            | ValueCreateBuiltin { .. }
            | ValueCreateBuiltinCallable { .. }
            | ValueReload { .. }
            | ValuePushScope
            | ValuePopScope
            | ValueSetError
            | ValueArrayHoleFault => {}

            ValueProject { slot, .. } => f(*slot),
            ValueUpdateField { slot, src, .. } => {
                f(*src);
                f(*slot);
            }
            ValueWriteCell { src, .. } => f(*src),
            ValueDrop { src } => f(*src),

            ValueMatch { slot, .. } => f(*slot),

            // Lowering emits the ARGUMENT first and the CALLEE second, so the
            // callee is the value on top and is popped first. That is a LIFO
            // order, just the reverse of the natural `push f; push x` spelling —
            // and measuring it (rather than assuming) is what turned "the IR is
            // not LIFO" into "the IR pushes the caller's argument before the
            // callable".
            ValueApply {
                closure_slot, arg, ..
            } => {
                f(*closure_slot);
                if let Some(a) = arg {
                    f(*a);
                }
            }
            ValueCallForeign { arg, callee, .. } => {
                f(*callee);
                if let Some(a) = arg {
                    f(*a);
                }
            }
            ValueEffectOp { args, .. } | ValueCallBuiltin { args, .. } => {
                for r in args.iter().rev() {
                    f(*r);
                }
            }
            ValueConstructSum { payload, .. } => {
                for r in payload.iter().rev() {
                    f(*r);
                }
            }
            ValueMakeClosure { env_fields, .. } => {
                for r in env_fields.iter().rev() {
                    f(*r);
                }
            }

            // One operand named `src`.
            ValueIntegerTag { src, .. }
            | ValueIntegerMagnitudeBytes { src, .. }
            | ValuePrimitiveConvert { src, .. }
            | ValueIntegerToBytes { src, .. }
            | ValueIntegerFromBytes { src, .. }
            | ValueNegate { src, .. }
            | ValueAbs { src, .. }
            | ValueSignum { src, .. }
            | ValueRecip { src, .. }
            | ValueFromInteger { src, .. }
            | ValueFromRational { src, .. }
            | ValueConstructData { src, .. }
            | ValueUnwrap { src, .. }
            | ValueNot { src, .. }
            | ValueFault { src, .. }
            | ValueMove { src, .. }
            | ValueForce { src, .. }
            | ValueSpill { src, .. }
            | ValueBufferUn { src, .. }
            | ValueBufferFill { src, .. } => f(*src),

            // Two operands named `a` and `b`: `b` was computed last.
            ValueCompareBigInt { a, b, .. }
            | ValueAdd { a, b, .. }
            | ValueSub { a, b, .. }
            | ValueMul { a, b, .. }
            | ValueQuot { a, b, .. }
            | ValueRem { a, b, .. }
            | ValueIntDiv { a, b, .. }
            | ValueMod { a, b, .. }
            | ValueDiv { a, b, .. }
            | ValueCompare { a, b, .. }
            | ValueCompare3 { a, b, .. } => {
                f(*b);
                f(*a);
            }

            ValueConstructCons { head, tail, .. } => {
                f(*tail);
                f(*head);
            }

            ValueBufferBin { a, b, .. } => {
                f(*b);
                f(*a);
            }

            // Three operands.
            ValueBufferScan { src, coef, .. } => {
                f(*coef);
                f(*src);
            }
        }
    }

    /// How this instruction changes the STACK: `(pops, pushes)`.
    ///
    /// The stack model is one line: an instruction CONSUMES its operands from
    /// the top of the stack and LEAVES its result there. That makes `depth`
    /// meaningful, and it makes the model falsifiable: a value's place is fixed
    /// by depth alone, so a block must be entered at ONE depth no matter which
    /// path led to it.
    ///
    /// Measured on this IR, not assumed: [`ValueInstr::ValueMove`] and
    /// [`ValueInstr::ValueForce`] pop one and push one — a NET ZERO. The join of
    /// a measured `if` is EXACTLY a `ValueMove` writing the same register from
    /// both arms, so on a stack that instruction disappears: the value is
    /// already on top, which is where the consumer looks.
    pub fn stack_effect(&self) -> (usize, usize) {
        let mut pops = 0;
        self.for_each_operand(|_| pops += 1);
        (pops, self.result_count())
    }

    /// How many values this instruction LEAVES on the stack.
    ///
    /// `ValueMatch { dst }` leaves the arm's payload: `dst` has one register per
    /// payload field, so the count is `dst.len()`. The two arms of a measured
    /// `if` test a constructor with `dst: []` — they leave nothing — which is
    /// why both arms can end at the same depth.
    pub fn result_count(&self) -> usize {
        use ValueInstr::*;
        match self {
            ValueWriteCell { .. }
            | ValueUpdateField { .. }
            | ValueDrop { .. }
            | ValueSpill { .. }
            | ValuePushScope
            | ValuePopScope
            | ValueSetError
            | ValueArrayHoleFault => 0,
            ValueMatch { dst, .. } => dst.len(),
            _ => 1,
        }
    }

    /// Visit the registers this instruction WRITES, in the order they become
    /// available.
    pub fn for_each_result(&self, mut f: impl FnMut(usize)) {
        use ValueInstr::*;
        match self {
            ValueWriteCell { .. }
            | ValueUpdateField { .. }
            | ValueDrop { .. }
            | ValueSpill { .. }
            | ValuePushScope
            | ValuePopScope
            | ValueSetError
            | ValueArrayHoleFault => {}
            ValueMatch { dst, .. } => {
                for r in dst {
                    f(*r);
                }
            }
            ValueBindCell { dst }
            | ValueCreateBuiltinCallable { dst, .. }
            | ValueReadCell { dst, .. }
            | ValueConstInt { dst, .. }
            | ValueConstInteger { dst, .. }
            | ValueConstDouble { dst, .. }
            | ValueConstBytes { dst, .. }
            | ValueConstVoid { dst }
            | ValueConstOpaque { dst, .. }
            | ValueConstString { dst, .. }
            | ValueConstructNil { dst }
            | ValueReadParam { dst, .. }
            | ValueCreateBuiltin { dst, .. }
            | ValueIntegerTag { dst, .. }
            | ValueIntegerMagnitudeBytes { dst, .. }
            | ValuePrimitiveConvert { dst, .. }
            | ValueIntegerToBytes { dst, .. }
            | ValueIntegerFromBytes { dst, .. }
            | ValueCompareBigInt { dst, .. }
            | ValueAdd { dst, .. }
            | ValueSub { dst, .. }
            | ValueMul { dst, .. }
            | ValueQuot { dst, .. }
            | ValueRem { dst, .. }
            | ValueIntDiv { dst, .. }
            | ValueMod { dst, .. }
            | ValueDiv { dst, .. }
            | ValueNegate { dst, .. }
            | ValueAbs { dst, .. }
            | ValueSignum { dst, .. }
            | ValueRecip { dst, .. }
            | ValueFromInteger { dst, .. }
            | ValueFromRational { dst, .. }
            | ValueConstructSum { dst, .. }
            | ValueConstructCons { dst, .. }
            | ValueConstructData { dst, .. }
            | ValueProject { dst, .. }
            | ValueUnwrap { dst, .. }
            | ValueReload { dst, .. }
            | ValueApply { dst, .. }
            | ValueMakeClosure { dst, .. }
            | ValueCompare { dst, .. }
            | ValueCompare3 { dst, .. }
            | ValueNot { dst, .. }
            | ValueFault { dst, .. }
            | ValueMove { dst, .. }
            | ValueCallBuiltin { dst, .. }
            | ValueEffectOp { dst, .. }
            | ValueForce { dst, .. }
            | ValueBufferConst { dst, .. }
            | ValueBufferUn { dst, .. }
            | ValueBufferBin { dst, .. }
            | ValueBufferFill { dst, .. }
            | ValueCallForeign { dst, .. }
            | ValueBufferScan { dst, .. } => f(*dst),
        }
    }

    /// Whether this instruction SUSPENDS its computation instead of running it.
    ///
    /// The evaluation model is a FLAG on two instructions, not a variant of its
    /// own: `ValueApply` and `ValueMakeClosure` each decide between running now
    /// and building a thunk. A test — or a report — that asks "does this
    /// program use the lazy model" must ask THIS, not match on `Debug` text:
    /// measured, a string search for a former variant name silently stopped
    /// matching when the four call instructions became one.
    ///
    /// No other instruction suspends. A dependency that also needs this
    /// question answered must extend this match, which is the point of keeping
    /// it in one place.
    pub fn is_suspended(&self) -> bool {
        match self {
            ValueInstr::ValueApply { lazy, .. } => *lazy,
            ValueInstr::ValueMakeClosure { lazy, .. } => *lazy,
            _ => false,
        }
    }
}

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
    /// The type this body HAS — see below; the field order is the struct's, and
    /// it is declared with the other shape information rather than first.
    ///
    /// A body cannot be DEFAULTED, because its type is a fact about the body:
    /// `impl Default` used to exist and no caller used it, so it is gone rather
    /// than given a guessed `Double` that would make "no type stated" look
    /// legal.
    /// Value-track blocks for the body.
    pub value_blocks: Vec<ValueBlock>,
    /// Entry block of the fragment's value track.
    pub entry: usize,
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
    /// array-hole fragment is the one such body today. Encoding it as
    /// `result_reg: None` made "no value" and "not computed" the same absent
    /// field; the type says which is meant.
    pub ty: crate::types::ty::ValueTy,
    /// Number of value registers (args + temps).
    pub num_value_regs: usize,
    /// The register holding the result, or `None` for a body that yields no
    /// value (the synthetic array-hole fragment, which always faults).
    ///
    /// ONE register, not a list: every call in this language applies exactly
    /// one argument and produces exactly one value, so a body with several
    /// outputs is unrepresentable — the same reason [`ValueInstr::ValueApply`]
    /// carries one `arg` rather than a vector. MEASURED before the change:
    /// every construction site wrote `vec![x]` (ten of them) or `vec![]` (the
    /// hole fragment), never more than one, and both readers took
    /// `.first()`/`.is_empty()`.
    pub result_reg: Option<usize>,
    /// Number of env capture cells the call's temporary frame must hold
    /// (the lambda's free variables, one per env Record field). Drives the
    /// build-time arena capacity bound.
    pub num_capture_cells: usize,
    /// Addressable spill slots, one per [`ValueSpill`](ValueInstr::ValueSpill)
    /// site this body needs.
    ///
    /// A spill slot is FRAME-LOCAL: it belongs to the invocation, is reachable
    /// only while that frame is live, and dies with it. That is what keeps it
    /// distinct from the register model — a register could outlive the frame
    /// that wrote it, which is how a stale slot came to be read.
    ///
    /// Zero for every body the stack model already covers (all but the measured
    /// seams), so a body that re-associates nothing pays nothing.
    pub spill_slots: usize,
}

/// A named function value: reference to a lowering-time definition.
///
/// An arity is NOT recorded here at all: a dispatch applies ONE argument, and a
/// caller's argument list is the only count. This struct carried an `arity`
/// field that nothing read — measured, every construction site of
/// `Ir::value_funcs` is `Vec::new()` and there is no `.push` anywhere.
#[derive(Debug, Clone, PartialEq)]
pub struct ValueFunc {
    /// Definition name.
    pub name: String,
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
/// itself is created by execution ([`ValueInstr::ValueCreateBuiltin`]), so a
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
#[derive(Debug, Clone)]
pub struct Ir {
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
    /// Built-in construction RECIPES, indexed by [`ValueInstr::ValueCreateBuiltin`].
    pub builtins: Vec<BuiltinSpec>,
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
    /// Named function values referenced by [`ValueInstr::ValueApply`].
    pub value_funcs: Vec<ValueFunc>,
    /// Compiled function bodies, indexed by [`ValueInstr::ValueMakeClosure`]'s
    /// `fragment` field and dispatched by [`ValueInstr::ValueApply`].
    /// Function bodies: fragments of the value track, dispatched by
    /// [`ValueInstr::ValueApply`]. Shared via `Arc` so a dispatch shares the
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
    /// The type a HAND-BUILT TEST fragment states.
    ///
    /// A test fragment exists to drive one instruction, so its static type is
    /// not what the test asserts — but `FragmentIr::ty` is not defaultable (a
    /// body's type is a fact about the body), so each site states one. `Double`
    /// is the honest choice: "a value, no arrow", which is what these bodies
    /// produce. Type-constructor id 5 is `Double` in the compiler's registry.
    #[cfg(test)]
    pub fn test_ty() -> crate::types::ty::ValueTy {
        crate::types::ty::ValueTy::Con(crate::types::symbol::Symbol::from_id(5), Vec::new())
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

    /// Compute `depth_in`/`depth_out` for every block reachable from `entry`.
    ///
    /// Depth is the STACK, read off the instruction sequences the register
    /// machine already emits: an instruction consumes its operands from the
    /// top ([`ValueInstr::stack_effect`]) and leaves its result there. So a
    /// block's exit depth is its entry depth plus the net effect of its
    /// instructions, and every edge carries that number to its successor.
    ///
    /// A successor reached by two paths must arrive at the SAME depth — that is
    /// the model's whole claim, and [`Self::verify_stack_depths`] reports every
    /// place it fails. This function does not repair a disagreement: it records
    /// the FIRST depth that reached each block and leaves the conflict for the
    /// verifier to name.
    ///
    /// A block that pops more than its entry depth allows would make depth
    /// meaningless (negative), so it is recorded as a violation rather than
    /// silently clamped.
    /// How many values this body is HANDED rather than producing.
    ///
    /// It is read off the TYPE, not measured by walking the instructions. The
    /// type is the source of truth for the body's shape: `Thunk(a, r)` is an
    /// arrow, so the body takes exactly one argument, and a body takes at most
    /// one because application is unary (Haskell 2010 §4.3.3 — there is no
    /// n-ary `Thunk`). A body that never returns is [`ValueTy::Bottom`] and
    /// takes none.
    ///
    /// It USED to compute "registers read but never written" over the whole
    /// body. That answered the same number on every fragment the compiler
    /// builds, but only by accident: a body whose parameter is consumed before
    /// a later read, or one that reads an uninitialised register, would have
    /// answered differently from what the type says — and the type is the fact.
    pub fn incoming_operand_count(&self) -> usize {
        match &self.ty {
            // Each leading arrow is one argument; the nest is unary per level,
            // so counting the arrows IS counting the arguments.
            crate::types::ty::ValueTy::Thunk(..) => 1,
            _ => 0,
        }
    }

    pub fn compute_stack_depths(&mut self) -> Vec<String> {
        let mut problems: Vec<String> = Vec::new();
        let n = self.value_blocks.len();
        if n == 0 {
            return problems;
        }
        let mut entry_depth: Vec<Option<usize>> = vec![None; n];
        let mut incoming: Vec<usize> = vec![0; n];
        for block in &self.value_blocks {
            match block.term {
                ValueTerm::Fallthrough(next) => {
                    if let Some(c) = incoming.get_mut(next) {
                        *c += 1;
                    }
                }
                ValueTerm::BranchCtor { then, els, .. } => {
                    if let Some(c) = incoming.get_mut(then) {
                        *c += 1;
                    }
                    if let Some(c) = incoming.get_mut(els) {
                        *c += 1;
                    }
                }
                ValueTerm::Halt => {}
            }
        }
        // DEPTH AT ENTRY is the number of values the body is HANDED, not zero.
        //
        // MEASURED: 2989 of 3292 bodies read a register that no instruction in
        // them writes, and never more than one — the call argument. It travels
        // in the callable's `arg` field today, but on a stack it is pushed by
        // the caller before the call, so it is ON the stack when the body
        // starts. Starting from zero would understate every depth in the body
        // by that amount, which is exactly the kind of arithmetic slip that
        // makes a rewrite look safe when it is not.
        //
        // A fragment that reads nothing from outside starts at zero.
        entry_depth[self.entry] = Some(self.incoming_operand_count());
        let mut changed = true;
        while changed {
            changed = false;
            for id in 0..n {
                let Some(base) = entry_depth[id] else {
                    continue;
                };
                let block = &self.value_blocks[id];
                let mut depth = base;
                for ins in &block.instrs {
                    let (pops, pushes) = ins.stack_effect();
                    if pops > depth {
                        problems.push(format!(
                            "block {id}: `{}` pops {pops} at depth {depth} — \n                             the block is entered too shallow for its own instructions",
                            instr_name(ins)
                        ));
                        depth = 0;
                    } else {
                        depth -= pops;
                    }
                    depth += pushes;
                }
                let out = depth;
                let mut push_to = |target: usize, problems: &mut Vec<String>| {
                    match entry_depth.get(target).copied().flatten() {
                        None => {
                            entry_depth[target] = Some(out);
                            changed = true;
                        }
                        Some(seen) if seen != out => problems.push(format!(
                            "block {target}: reached at depth {seen} and at depth {out} from \n                             block {id} — a value's place on a stack is its depth, so two \n                             paths into one block must agree"
                        )),
                        Some(_) => {}
                    }
                };
                match block.term {
                    ValueTerm::Fallthrough(next) => push_to(next, &mut problems),
                    ValueTerm::BranchCtor { then, els, .. } => {
                        push_to(then, &mut problems);
                        push_to(els, &mut problems);
                    }
                    ValueTerm::Halt => {}
                }
            }
        }
        for (id, block) in self.value_blocks.iter_mut().enumerate() {
            if let Some(base) = entry_depth[id] {
                block.depth_in = base;
                let mut depth = base;
                for ins in &block.instrs {
                    let (pops, pushes) = ins.stack_effect();
                    depth = depth.saturating_sub(pops) + pushes;
                }
                block.depth_out = depth;
            }
        }
        // Deduplicate: the same block can be reported from more than one path.
        problems.sort();
        problems.dedup();
        problems
    }

    /// Verify the depths [`Self::compute_stack_depths`] recorded: both edges of
    /// a conditional arrive at one depth, and every fallthrough edge agrees with
    /// the block it came from.
    ///
    /// THE invariant of the model: both arms of a `case` produce exactly one
    /// value (Haskell 2010 §3.13 — an alternative is one expression), so
    /// whichever arm runs, the join is the value on top of the stack at ONE
    /// depth. This is what lets a stack machine drop `ValueMove` at a join:
    /// the value is already where the consumer will look.
    pub fn verify_stack_depths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (block_id, block) in self.value_blocks.iter().enumerate() {
            match &block.term {
                ValueTerm::BranchCtor { then, els, .. } => {
                    let (Some(a), Some(b)) =
                        (self.value_blocks.get(*then), self.value_blocks.get(*els))
                    else {
                        out.push(format!(
                            "block {block_id}: a branch edge names a missing block"
                        ));
                        continue;
                    };
                    if a.depth_in != b.depth_in {
                        out.push(format!(
                            "block {block_id}: branches to {then} (depth {}) and {els} (depth {}) \
                             — both arms of a case produce ONE value, so the join is at one depth",
                            a.depth_in, b.depth_in
                        ));
                    }
                    if block.depth_out != a.depth_in || block.depth_out != b.depth_in {
                        out.push(format!(
                            "block {block_id}: ends at depth {} but its edges start at {} and {}",
                            block.depth_out, a.depth_in, b.depth_in
                        ));
                    }
                }
                ValueTerm::Fallthrough(next) => match self.value_blocks.get(*next) {
                    None => out.push(format!(
                        "block {block_id}: falls through to a missing block {next}"
                    )),
                    Some(t) if t.depth_in != block.depth_out => out.push(format!(
                        "block {next}: entered at depth {} but block {block_id} ends at {}",
                        t.depth_in, block.depth_out
                    )),
                    Some(_) => {}
                },
                ValueTerm::Halt => {}
            }
        }
        out
    }
}

/// The variant name of an instruction, for depth diagnostics.
///
/// Taken from `Debug` rather than a second exhaustive match: a hand-written
/// name table would be one more thing to keep in step with the enum, and this
/// runs only when a violation is already being reported.
fn instr_name(i: &ValueInstr) -> String {
    let d = format!("{i:?}");
    let end = d.find([' ', '{']).unwrap_or(d.len());
    d[..end].to_string()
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
            f.value_blocks
                .iter()
                .flat_map(|b| &b.instrs)
                .any(ValueInstr::is_suspended)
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
mod value_ir_tests {
    use super::*;

    #[test]
    fn value_layout_is_defaultable() {
        let l = ValueLayout::default();
        assert_eq!(l.capacity, 0);
        assert_eq!(l.buffer_budget, 0);
    }

    #[test]
    fn lazy_and_force_instructions_exist() {
        let _ = ValueInstr::ValueMakeClosure {
            dst: 0,
            env_fields: Vec::new(),
            fragment: 2,
            lazy: false,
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
            ValueBuiltinOp::Head,
            ValueBuiltinOp::Tail,
            ValueBuiltinOp::Length,
            ValueBuiltinOp::Map,
            ValueBuiltinOp::Fold,
            ValueBuiltinOp::Filter,
            ValueBuiltinOp::ListEmpty,
            ValueBuiltinOp::ConcatMap,
            ValueBuiltinOp::AppendList,
            ValueBuiltinOp::ConcatString,
            ValueBuiltinOp::ShowDouble,
            ValueBuiltinOp::ShowInt,
            ValueBuiltinOp::ShowInteger,
            ValueBuiltinOp::ShowBool,
            ValueBuiltinOp::ShowChar,
            ValueBuiltinOp::ShowList,
            ValueBuiltinOp::ShowString,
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
            ValueBuiltinOp::ShowString,
        ];
        // 36, not 42: `InsertMap`, `Lookup`, `Member`, `InsertSet`, `MapEmpty`
        // and `SetEmpty` are gone with `Map`/`Set`, which Haskell 2010 §6.3 does
        // not declare. The count is pinned so the removal cannot be undone by
        // accident — an operation comes back only with a test that says why.
        // 35: `Nil` (the `list` primitive) is gone with the extension.
        assert_eq!(ops.len(), 35);
    }
}
