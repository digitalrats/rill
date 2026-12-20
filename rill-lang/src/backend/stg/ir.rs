//! STG-like core IR: one generalized statement form, one operation table, and
//! the program-wide function table the machine dispatches through.
//!
//! The old value-track IR (`Stmt`/`Rhs`/`Op` in `crate::ir`) already separates
//! statements, atoms and terminators, but still keeps three operation families:
//! `Op::Builtin(ValueBuiltinOp)`, `Op::Effect(ValueEffectOp)`, and the various
//! `Op::*` variants. This module collapses all of them into one shape:
//!
//! * a statement is `StgStmt::Let { dst, op, args }`, where `op` is either a
//!   machine intrinsic (`StgOp::*`) or `StgOp::Call(FuncId)` into the function
//!   table;
//! * every function — primitive, constructor, closure, host FFI function — is a
//!   `FuncDef` in the table and is called through the ONE `Call` operation;
//! * atoms are registers or `#`-typed literals (`crate::ir::Lit`), never a
//!   parallel scalar representation;
//! * control is `crate::ir::Term::{Jump, Case, Halt}`.
//!
//! The table is built once per program by `translate::CoreProgram::from_ir`
//! and is the shared program image for the explicit-frame machine and the
//! future Cranelift JIT.

use num_bigint::BigInt;

use crate::ir::{Atom, BinArith, CmpOp, Term, UnOp, ValueBuiltinOp, ValueEffectOp};

/// Index into [`CoreProgram::funcs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct FuncId(pub(crate) u32);

impl FuncId {
    /// The raw table index.
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

impl From<u32> for FuncId {
    fn from(v: u32) -> Self {
        FuncId(v)
    }
}

/// The operation of one core statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StgOp {
    /// Call a function-table entry with the statement's argument atoms.
    Call(FuncId),
    /// Apply a first-class callable (unary, or niladic when no argument atom is
    /// present). `lazy` requests suspension in the lazy model.
    Apply {
        /// Whether this application is suspended (a thunk) rather than run now.
        lazy: bool,
    },
    /// Force an atom to WHNF and bind a copy of the head.
    Force,
    /// Move an arena ref between registers.
    Move,
    /// Copy a value or materialize a literal atom into a fresh register value.
    Copy,
    /// Drop a value (release one register claim).
    Drop,
    /// Project one field of a constructor value.
    Project(u32),
    /// COW-mutate one field of a record.
    UpdateField(u32),
    /// Unwrap a newtype to its inner value.
    Unwrap,
    /// Bind a fresh cell for a local variable.
    BindCell,
    /// Read a variable cell (capture index inside a fragment).
    ReadCell(u32),
    /// Write a value atom into an existing cell.
    WriteCell,
}

/// One core statement: bind one operation result to a local register.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StgStmt {
    /// Destination register, or `None` for an effect-only operation.
    pub(crate) dst: Option<usize>,
    /// The operation to run.
    pub(crate) op: StgOp,
    /// Argument atoms in application order.
    pub(crate) args: Vec<Atom>,
}

/// A straight-line run of core statements ending in one terminator.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CoreBlock {
    /// Statements executed in order.
    pub(crate) stmts: Vec<StgStmt>,
    /// How the block ends.
    pub(crate) term: Term,
}

impl Default for CoreBlock {
    fn default() -> Self {
        CoreBlock {
            stmts: Vec::new(),
            term: Term::Halt,
        }
    }
}

/// What a core fragment's body is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CoreBody {
    /// A block graph written in the language (or lowered by the compiler).
    Blocks {
        /// The blocks of this body.
        blocks: Vec<CoreBlock>,
        /// Entry block of the body.
        entry: usize,
    },
    /// A body that is one builtin function with a known arity.
    Builtin {
        /// The builtin symbol (resolved in the unified registry).
        symbol: String,
        /// How many arguments the body consumes before it runs.
        arity: usize,
    },
}

/// One compiled core fragment (a declaration body, a lambda, a partial
/// application or a primitive body).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CoreFragment {
    /// What the body IS.
    pub(crate) body: CoreBody,
    /// Number of value registers (arguments + temporaries).
    pub(crate) num_value_regs: usize,
    /// Number of captured environment fields.
    pub(crate) num_capture_cells: usize,
}

impl CoreFragment {
    /// The block graph when this body is a block graph; empty for a builtin
    /// body.
    pub(crate) fn blocks_ref(&self) -> &[CoreBlock] {
        match &self.body {
            CoreBody::Blocks { blocks, .. } => blocks,
            CoreBody::Builtin { .. } => &[],
        }
    }

    /// The entry block of a block-graph body.
    pub(crate) fn entry(&self) -> usize {
        match &self.body {
            CoreBody::Blocks { entry, .. } => *entry,
            CoreBody::Builtin { .. } => 0,
        }
    }

    /// The builtin symbol of a builtin body, if any.
    pub(crate) fn builtin_symbol(&self) -> Option<&str> {
        match &self.body {
            CoreBody::Builtin { symbol, .. } => Some(symbol.as_str()),
            CoreBody::Blocks { .. } => None,
        }
    }

    /// The arity of a builtin body, if any.
    pub(crate) fn builtin_arity(&self) -> Option<usize> {
        match &self.body {
            CoreBody::Builtin { arity, .. } => Some(*arity),
            CoreBody::Blocks { .. } => None,
        }
    }
}

/// One top-level declaration in core form.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CoreDecl {
    /// The declaration's source name.
    pub(crate) name: String,
    /// Its compiled body, when it has a standalone one.
    pub(crate) fragment: Option<CoreFragment>,
}

/// What a constructor function builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CtorKind {
    /// A `Sum(tag, fields)` constructor with the given declaration tag.
    Sum(u32),
    /// The empty lazy list `Nil`.
    Nil,
    /// The lazy cons constructor (`:`): a `Value::Cons(head, tail)` that does
    /// NOT force its tail.
    LazyCons,
}

/// The kind of a function-table entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FuncKind {
    /// A builtin function entry, resolved by SYMBOL in the unified builtin
    /// registry (`crate::backend::registry`). Compiler primitives and host
    /// entries share this one shape: the registry decides which implementation
    /// the symbol names.
    Builtin {
        /// The canonical symbol (`__add_int`, `map`, `runST`, …).
        symbol: String,
    },
    /// A representation-level operation that still carries a payload (a
    /// comparison operator, a literal, an opaque handle, a buffer kernel, a
    /// parameter index): the migration bridge until these become machine
    /// intrinsics or payload-free registry entries.
    Prim(Prim),
    /// A data constructor.
    Ctor(CtorKind),
    /// A closure over a fragment (eager `lazy: false` or suspended `lazy: true`).
    Closure {
        /// Fragment index into [`CoreProgram::fragments`].
        fragment: u32,
        /// Whether the closure is a suspended thunk.
        lazy: bool,
    },
}

/// One function-table entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FuncDef {
    /// Canonical symbol (`__add_int`, `map`, `runST`, `__ctor#0`, `[]`, `:`,
    /// `fragment#3`, host symbol).
    pub(crate) name: String,
    /// Number of arguments the entry consumes before it runs.
    pub(crate) arity: usize,
    /// What the entry does.
    pub(crate) kind: FuncKind,
}

/// The program's function table: the ONE operation registry.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct FuncTable {
    /// All entries, indexed by [`FuncId`].
    pub(crate) funcs: Vec<FuncDef>,
}

impl FuncTable {
    /// Look up an entry by id.
    pub(crate) fn get(&self, id: FuncId) -> Option<&FuncDef> {
        self.funcs.get(id.index())
    }
}

/// One primitive operation: the flat union of the old `ValueBuiltinOp`,
/// `ValueEffectOp`, and the op-level semantic operations. There is no
/// Builtin-vs-Effect split at this level.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Prim {
    // ---- former ValueBuiltinOp variants ----
    /// Prepend an element to a list.
    Cons,
    /// Lazy cons constructor.
    LazyCons,
    /// Read the first element of a list (a `Maybe`).
    Head,
    /// Drop the first element of a list.
    Tail,
    /// Count elements of a list/set/map/array.
    Length,
    /// Map a function over a list.
    Map,
    /// Keep the elements satisfying a predicate.
    Filter,
    /// Allocate an empty list.
    ListEmpty,
    /// Concatenate-mapping over a list.
    ConcatMap,
    /// Concatenate two lists.
    AppendList,
    /// Concatenate two strings.
    ConcatString,
    /// Render a Double as a String.
    ShowDouble,
    /// Render an Int as a String.
    ShowInt,
    /// Render an Integer as a String.
    ShowInteger,
    /// Which literal constructor a magnitude maps to.
    IntegerTag,
    /// The `ByteArray#` length a magnitude would occupy.
    IntegerMagnitudeBytes,
    /// The Prelude-internal bottom (`__fault`).
    FaultPrim,
    /// `negate` on `Int`.
    NegateInt,
    /// `negate` on `Integer`.
    NegateInteger,
    /// `negate` on `Double`.
    NegateDouble,
    /// `abs` on `Int`.
    AbsInt,
    /// `abs` on `Integer`.
    AbsInteger,
    /// `abs` on `Double`.
    AbsDouble,
    /// `signum` on `Int`.
    SignumInt,
    /// `signum` on `Integer`.
    SignumInteger,
    /// `signum` on `Double`.
    SignumDouble,
    /// `<` on `Int`.
    LtInt,
    /// `<` on `Integer`.
    LtInteger,
    /// `<` on `Double`.
    LtDouble,
    /// `<` on `Char`.
    LtChar,
    /// `==` on `Int`.
    EqInt,
    /// `==` on `Integer`.
    EqInteger,
    /// `==` on `Double`.
    EqDouble,
    /// `==` on `Char`.
    EqChar,
    /// `quot` on `Int`.
    QuotInt,
    /// `quot` on `Integer`.
    QuotInteger,
    /// `rem` on `Int`.
    RemInt,
    /// `rem` on `Integer`.
    RemInteger,
    /// `div` on `Int`.
    DivInt,
    /// `div` on `Integer`.
    DivInteger,
    /// `mod` on `Int`.
    ModInt,
    /// `mod` on `Integer`.
    ModInteger,
    /// `toInteger` from `Int`.
    ToIntegerInt,
    /// `toInteger` on `Integer`.
    ToIntegerInteger,
    /// `negate` on a buffer.
    NegateBuffer,
    /// `abs` on a buffer.
    AbsBuffer,
    /// `signum` on a buffer.
    SignumBuffer,
    /// `recip` on `Double`.
    RecipDouble,
    /// `recip` on a buffer.
    RecipBuffer,
    /// `+` on `Int`.
    AddInt,
    /// `+` on `Integer`.
    AddInteger,
    /// `+` on `Double`.
    AddDouble,
    /// `-` on `Int`.
    SubInt,
    /// `-` on `Integer`.
    SubInteger,
    /// `-` on `Double`.
    SubDouble,
    /// `*` on `Int`.
    MulInt,
    /// `*` on `Integer`.
    MulInteger,
    /// `*` on `Double`.
    MulDouble,
    /// `fromInteger` to `Int`.
    FromIntegerInt,
    /// `fromInteger` to `Integer`.
    FromIntegerInteger,
    /// `fromInteger` to `Double`.
    FromIntegerDouble,
    /// `fromRational` to `Double`.
    FromRationalDouble,
    /// `fromInteger` to a buffer.
    FromIntegerBuffer,
    /// `fromRational` to a buffer.
    FromRationalBuffer,
    /// `+` on buffers.
    AddBuffer,
    /// `-` on buffers.
    SubBuffer,
    /// `*` on buffers.
    MulBuffer,
    /// `/` on buffers.
    DivBuffer,
    /// `/` on `Double`.
    DivDouble,
    /// Build an immutable array from bounds and elements.
    ArrayFromList,
    /// Read an array's stored bounds.
    ArrayBounds,
    /// Read an array's flat elements as a list.
    ArrayElems,
    /// Read an element at a flat offset.
    ArrayIndexFlat,
    /// Update an array at flat offsets.
    ArrayUpdate,
    /// Accumulate into an array at flat offsets.
    ArrayAccum,
    /// Build an array from a buffer.
    ArrayFromBuffer,
    /// Build a buffer from an array.
    BufferFromArray,
    /// Compare two buffers lexicographically.
    BufferCompare,
    /// Fill a buffer with one scalar.
    BufferFromDouble,
    /// Inclusive `Int` range of a bounds pair.
    ListRange,
    /// Lenient `arrayFromList` with a range-size check.
    ArrayFromListChecked,
    /// Build an array from index-typed associations.
    ArrayFromAssocs,
    /// Build an array with every position seeded.
    ArraySeed,
    /// Greatest common divisor of two `Integer`s.
    Gcd,
    /// `Data.Ratio`'s smart constructor `(%)`.
    RatioPercent,
    // ---- former ValueEffectOp variants ----
    /// `runST`: run an ST computation in a fresh region.
    RunST,
    /// Allocate an STRef cell.
    NewStRef,
    /// Read an STRef cell.
    ReadStRef,
    /// Write an STRef cell.
    WriteStRef,
    /// Modify an STRef cell with a closure.
    ModifyStRef,
    /// Allocate an STArray cell.
    NewArrayFlat,
    /// Read an STArray element.
    ReadArrayFlat,
    /// Write an STArray element.
    WriteArrayFlat,
    /// Modify an STArray element with a closure.
    ModifyArrayFlat,
    /// Read an STArray cell's bounds.
    GetArrayBounds,
    /// Read an STArray cell's elements.
    GetArrayElems,
    /// Allocate an STArray cell seeded from a list.
    NewArrayFromListFlat,
    /// `runSTArray`: run ST and freeze the STArray result.
    RunSTArray,
    /// Allocate an STBuffer cell.
    NewBuffer,
    /// Fill an STBuffer in place.
    BufferFillEffect,
    /// Run an STM transaction.
    Atomically,
    /// Abandon the current transaction attempt.
    Retry,
    /// Allocate a TVar.
    NewTVar,
    /// Read a TVar.
    ReadTVar,
    /// Write a TVar.
    WriteTVar,
    /// Run the left STM action, falling back to the right on `retry`.
    OrElse,
    /// Schedule an IO action to run later.
    ForkIO,
    /// Allocate a memory input stream from a list.
    StreamFromList,
    /// Drain a memory input stream into a list.
    StreamToList,
    /// Write a `Maybe` into an output stream.
    StreamWrite,
    /// Read one element of an input stream.
    StreamRead,
    /// Check whether an input stream is at EOF.
    StreamAtEnd,
    /// Push a value back onto an input stream.
    StreamUnread,
    /// Connect an input stream to an output stream.
    StreamConnect,
    /// Wrap an `IO (Maybe a)` action as an input stream.
    StreamMakeInput,
    /// Wrap a `Maybe a -> IO ()` handler as an output stream.
    StreamMakeOutput,
    // ---- former Op-level semantic operations ----
    /// Structural total-order comparison (literal pattern tests).
    Compare(CmpOp),
    /// `error`/`__fault` with a message atom.
    Fault,
    /// Latch the non-exhaustive match fault.
    SetError,
    /// Latch the array-hole fault.
    ArrayHoleFault,
    /// Build a `[Char]` cons chain from host text.
    StringLit(String),
    /// Build an `Integer` sum from an exact `BigInt`.
    IntegerLit(Box<BigInt>),
    /// An opaque runtime handle constant.
    Opaque(u32),
    /// Fill a whole buffer with a constant.
    BufferConst(f64),
    /// Unary element-wise buffer operation.
    BufferUn(UnOp),
    /// Binary element-wise buffer operation.
    BufferBin(BinArith),
    /// Fill a fresh buffer with a scalar atom.
    BufferFill,
    /// One-pole buffer scan.
    BufferScan,
    /// Create a built-in instance from an IR recipe.
    CreateBuiltin(usize),
    /// Read a named parameter by its IR declaration index.
    ReadParam(usize),
    /// Whole-buffer foreign built-in call.
    CallForeign,
}

impl Prim {
    /// Convert an old `ValueBuiltinOp` into the unified primitive.
    pub(crate) fn from_builtin(op: ValueBuiltinOp) -> Prim {
        use ValueBuiltinOp as B;
        match op {
            B::Cons => Prim::Cons,
            B::LazyCons => Prim::LazyCons,
            B::Head => Prim::Head,
            B::Tail => Prim::Tail,
            B::Length => Prim::Length,
            B::Map => Prim::Map,
            B::Filter => Prim::Filter,
            B::ListEmpty => Prim::ListEmpty,
            B::ConcatMap => Prim::ConcatMap,
            B::AppendList => Prim::AppendList,
            B::ConcatString => Prim::ConcatString,
            B::ShowDouble => Prim::ShowDouble,
            B::ShowInt => Prim::ShowInt,
            B::ShowInteger => Prim::ShowInteger,
            B::IntegerTag => Prim::IntegerTag,
            B::IntegerMagnitudeBytes => Prim::IntegerMagnitudeBytes,
            B::Fault => Prim::FaultPrim,
            B::NegateInt => Prim::NegateInt,
            B::NegateInteger => Prim::NegateInteger,
            B::NegateDouble => Prim::NegateDouble,
            B::AbsInt => Prim::AbsInt,
            B::AbsInteger => Prim::AbsInteger,
            B::AbsDouble => Prim::AbsDouble,
            B::SignumInt => Prim::SignumInt,
            B::SignumInteger => Prim::SignumInteger,
            B::SignumDouble => Prim::SignumDouble,
            B::LtInt => Prim::LtInt,
            B::LtInteger => Prim::LtInteger,
            B::LtDouble => Prim::LtDouble,
            B::LtChar => Prim::LtChar,
            B::EqInt => Prim::EqInt,
            B::EqInteger => Prim::EqInteger,
            B::EqDouble => Prim::EqDouble,
            B::EqChar => Prim::EqChar,
            B::QuotInt => Prim::QuotInt,
            B::QuotInteger => Prim::QuotInteger,
            B::RemInt => Prim::RemInt,
            B::RemInteger => Prim::RemInteger,
            B::DivInt => Prim::DivInt,
            B::DivInteger => Prim::DivInteger,
            B::ModInt => Prim::ModInt,
            B::ModInteger => Prim::ModInteger,
            B::ToIntegerInt => Prim::ToIntegerInt,
            B::ToIntegerInteger => Prim::ToIntegerInteger,
            B::NegateBuffer => Prim::NegateBuffer,
            B::AbsBuffer => Prim::AbsBuffer,
            B::SignumBuffer => Prim::SignumBuffer,
            B::RecipDouble => Prim::RecipDouble,
            B::RecipBuffer => Prim::RecipBuffer,
            B::AddInt => Prim::AddInt,
            B::AddInteger => Prim::AddInteger,
            B::AddDouble => Prim::AddDouble,
            B::SubInt => Prim::SubInt,
            B::SubInteger => Prim::SubInteger,
            B::SubDouble => Prim::SubDouble,
            B::MulInt => Prim::MulInt,
            B::MulInteger => Prim::MulInteger,
            B::MulDouble => Prim::MulDouble,
            B::FromIntegerInt => Prim::FromIntegerInt,
            B::FromIntegerInteger => Prim::FromIntegerInteger,
            B::FromIntegerDouble => Prim::FromIntegerDouble,
            B::FromRationalDouble => Prim::FromRationalDouble,
            B::FromIntegerBuffer => Prim::FromIntegerBuffer,
            B::FromRationalBuffer => Prim::FromRationalBuffer,
            B::AddBuffer => Prim::AddBuffer,
            B::SubBuffer => Prim::SubBuffer,
            B::MulBuffer => Prim::MulBuffer,
            B::DivBuffer => Prim::DivBuffer,
            B::DivDouble => Prim::DivDouble,
            B::ArrayFromList => Prim::ArrayFromList,
            B::ArrayBounds => Prim::ArrayBounds,
            B::ArrayElems => Prim::ArrayElems,
            B::ArrayIndexFlat => Prim::ArrayIndexFlat,
            B::ArrayUpdate => Prim::ArrayUpdate,
            B::ArrayAccum => Prim::ArrayAccum,
            B::ArrayFromBuffer => Prim::ArrayFromBuffer,
            B::BufferFromArray => Prim::BufferFromArray,
            B::BufferCompare => Prim::BufferCompare,
            B::BufferFromDouble => Prim::BufferFromDouble,
            B::ListRange => Prim::ListRange,
            B::ArrayFromListChecked => Prim::ArrayFromListChecked,
            B::ArrayFromAssocs => Prim::ArrayFromAssocs,
            B::ArraySeed => Prim::ArraySeed,
            B::Gcd => Prim::Gcd,
            B::RatioPercent => Prim::RatioPercent,
        }
    }

    /// Convert an old `ValueEffectOp` into the unified primitive.
    pub(crate) fn from_effect(op: ValueEffectOp) -> Prim {
        use ValueEffectOp as E;
        match op {
            E::RunST => Prim::RunST,
            E::NewStRef => Prim::NewStRef,
            E::ReadStRef => Prim::ReadStRef,
            E::WriteStRef => Prim::WriteStRef,
            E::ModifyStRef => Prim::ModifyStRef,
            E::NewArrayFlat => Prim::NewArrayFlat,
            E::ReadArrayFlat => Prim::ReadArrayFlat,
            E::WriteArrayFlat => Prim::WriteArrayFlat,
            E::ModifyArrayFlat => Prim::ModifyArrayFlat,
            E::GetArrayBounds => Prim::GetArrayBounds,
            E::GetArrayElems => Prim::GetArrayElems,
            E::NewArrayFromListFlat => Prim::NewArrayFromListFlat,
            E::RunSTArray => Prim::RunSTArray,
            E::NewBuffer => Prim::NewBuffer,
            E::BufferFill => Prim::BufferFillEffect,
            E::Atomically => Prim::Atomically,
            E::Retry => Prim::Retry,
            E::NewTVar => Prim::NewTVar,
            E::ReadTVar => Prim::ReadTVar,
            E::WriteTVar => Prim::WriteTVar,
            E::OrElse => Prim::OrElse,
            E::ForkIO => Prim::ForkIO,
            E::StreamFromList => Prim::StreamFromList,
            E::StreamToList => Prim::StreamToList,
            E::StreamWrite => Prim::StreamWrite,
            E::StreamRead => Prim::StreamRead,
            E::StreamAtEnd => Prim::StreamAtEnd,
            E::StreamUnread => Prim::StreamUnread,
            E::StreamConnect => Prim::StreamConnect,
            E::StreamMakeInput => Prim::StreamMakeInput,
            E::StreamMakeOutput => Prim::StreamMakeOutput,
        }
    }

    /// The canonical symbol for this primitive. It matches the language-side
    /// primitive spelling where one exists (`map`, `runST`, `__add_int`, ...).
    pub(crate) fn symbol(&self) -> String {
        match self {
            Prim::Cons => "cons".into(),
            Prim::LazyCons => ":".into(),
            Prim::Head => "head".into(),
            Prim::Tail => "tail".into(),
            Prim::Length => "length".into(),
            Prim::Map => "map".into(),
            Prim::Filter => "filter".into(),
            Prim::ListEmpty => "listEmpty".into(),
            Prim::ConcatMap => "concatMap".into(),
            Prim::AppendList => "__append_list".into(),
            Prim::ConcatString => "__concat_string".into(),
            Prim::ShowDouble => "__show_double".into(),
            Prim::ShowInt => "__show_int".into(),
            Prim::ShowInteger => "__show_integer".into(),
            Prim::IntegerTag => "__integer_tag".into(),
            Prim::IntegerMagnitudeBytes => "__integer_magnitude_bytes".into(),
            Prim::FaultPrim => "__fault".into(),
            Prim::NegateInt => "__negate_int".into(),
            Prim::NegateInteger => "__negate_integer".into(),
            Prim::NegateDouble => "__negate_double".into(),
            Prim::AbsInt => "__abs_int".into(),
            Prim::AbsInteger => "__abs_integer".into(),
            Prim::AbsDouble => "__abs_double".into(),
            Prim::SignumInt => "__signum_int".into(),
            Prim::SignumInteger => "__signum_integer".into(),
            Prim::SignumDouble => "__signum_double".into(),
            Prim::LtInt => "__lt_int".into(),
            Prim::LtInteger => "__lt_integer".into(),
            Prim::LtDouble => "__lt_double".into(),
            Prim::LtChar => "__lt_char".into(),
            Prim::EqInt => "__eq_int".into(),
            Prim::EqInteger => "__eq_integer".into(),
            Prim::EqDouble => "__eq_double".into(),
            Prim::EqChar => "__eq_char".into(),
            Prim::QuotInt => "__quot_int".into(),
            Prim::QuotInteger => "__quot_integer".into(),
            Prim::RemInt => "__rem_int".into(),
            Prim::RemInteger => "__rem_integer".into(),
            Prim::DivInt => "__div_int".into(),
            Prim::DivInteger => "__div_integer".into(),
            Prim::ModInt => "__mod_int".into(),
            Prim::ModInteger => "__mod_integer".into(),
            Prim::ToIntegerInt => "__to_integer_int".into(),
            Prim::ToIntegerInteger => "__to_integer_integer".into(),
            Prim::NegateBuffer => "__negate_buffer".into(),
            Prim::AbsBuffer => "__abs_buffer".into(),
            Prim::SignumBuffer => "__signum_buffer".into(),
            Prim::RecipDouble => "__recip_double".into(),
            Prim::RecipBuffer => "__recip_buffer".into(),
            Prim::AddInt => "__add_int".into(),
            Prim::AddInteger => "__add_integer".into(),
            Prim::AddDouble => "__add_double".into(),
            Prim::SubInt => "__sub_int".into(),
            Prim::SubInteger => "__sub_integer".into(),
            Prim::SubDouble => "__sub_double".into(),
            Prim::MulInt => "__mul_int".into(),
            Prim::MulInteger => "__mul_integer".into(),
            Prim::MulDouble => "__mul_double".into(),
            Prim::FromIntegerInt => "__from_integer_int".into(),
            Prim::FromIntegerInteger => "__from_integer_integer".into(),
            Prim::FromIntegerDouble => "__from_integer_double".into(),
            Prim::FromRationalDouble => "__from_rational_double".into(),
            Prim::FromIntegerBuffer => "__from_integer_buffer".into(),
            Prim::FromRationalBuffer => "__from_rational_buffer".into(),
            Prim::AddBuffer => "__add_buffer".into(),
            Prim::SubBuffer => "__sub_buffer".into(),
            Prim::MulBuffer => "__mul_buffer".into(),
            Prim::DivBuffer => "__div_buffer".into(),
            Prim::DivDouble => "__div_double".into(),
            Prim::ArrayFromList => "arrayFromList".into(),
            Prim::ArrayBounds => "arrayBounds".into(),
            Prim::ArrayElems => "arrayElems".into(),
            Prim::ArrayIndexFlat => "arrayIndexFlat".into(),
            Prim::ArrayUpdate => "arrayUpdate".into(),
            Prim::ArrayAccum => "arrayAccum".into(),
            Prim::ArrayFromBuffer => "arrayFromBuffer".into(),
            Prim::BufferFromArray => "bufferFromArray".into(),
            Prim::BufferCompare => "bufferCompare".into(),
            Prim::BufferFromDouble => "bufferFromDouble".into(),
            Prim::ListRange => "listRange".into(),
            Prim::ArrayFromListChecked => "arrayFromListChecked".into(),
            Prim::ArrayFromAssocs => "arrayFromAssocs".into(),
            Prim::ArraySeed => "arraySeed".into(),
            Prim::Gcd => "__gcd".into(),
            Prim::RatioPercent => "__ratio_percent".into(),
            Prim::RunST => "runST".into(),
            Prim::NewStRef => "newSTRef".into(),
            Prim::ReadStRef => "readSTRef".into(),
            Prim::WriteStRef => "writeSTRef".into(),
            Prim::ModifyStRef => "modifySTRef".into(),
            Prim::NewArrayFlat => "newArrayFlat".into(),
            Prim::ReadArrayFlat => "readArrayFlat".into(),
            Prim::WriteArrayFlat => "writeArrayFlat".into(),
            Prim::ModifyArrayFlat => "modifyArrayFlat".into(),
            Prim::GetArrayBounds => "getBounds".into(),
            Prim::GetArrayElems => "getElems".into(),
            Prim::NewArrayFromListFlat => "newArrayFromListFlat".into(),
            Prim::RunSTArray => "runSTArray".into(),
            Prim::NewBuffer => "newBuffer".into(),
            Prim::BufferFillEffect => "bufferFillInPlace".into(),
            Prim::Atomically => "atomically".into(),
            Prim::Retry => "retry".into(),
            Prim::NewTVar => "newTVar".into(),
            Prim::ReadTVar => "readTVar".into(),
            Prim::WriteTVar => "writeTVar".into(),
            Prim::OrElse => "orElse".into(),
            Prim::ForkIO => "forkIO".into(),
            Prim::StreamFromList => "fromList".into(),
            Prim::StreamToList => "readAll".into(),
            Prim::StreamWrite => "write".into(),
            Prim::StreamRead => "read".into(),
            Prim::StreamAtEnd => "atEnd".into(),
            Prim::StreamUnread => "unread".into(),
            Prim::StreamConnect => "connect".into(),
            Prim::StreamMakeInput => "makeInputStream".into(),
            Prim::StreamMakeOutput => "makeOutputStream".into(),
            Prim::Compare(_) => "compare".into(),
            Prim::Fault => "__error_fault".into(),
            Prim::SetError => "__set_error".into(),
            Prim::ArrayHoleFault => "__array_hole".into(),
            Prim::StringLit(_) => "stringLit".into(),
            Prim::IntegerLit(_) => "integerLit".into(),
            Prim::Opaque(id) => format!("opaque#{id}"),
            Prim::BufferConst(_) => "bufferConst".into(),
            Prim::BufferUn(_) => "bufferUn".into(),
            Prim::BufferBin(_) => "bufferBin".into(),
            Prim::BufferFill => "bufferFill".into(),
            Prim::BufferScan => "bufferScan".into(),
            Prim::CreateBuiltin(i) => format!("createBuiltin#{i}"),
            Prim::ReadParam(i) => format!("readParam#{i}"),
            Prim::CallForeign => "callForeign".into(),
        }
    }

    /// How many arguments this primitive consumes when called through the
    /// function table (`arity` of a `FuncDef`).
    pub(crate) fn arity(&self) -> usize {
        match self {
            Prim::ListEmpty
            | Prim::StringLit(_)
            | Prim::IntegerLit(_)
            | Prim::Opaque(_)
            | Prim::BufferConst(_)
            | Prim::SetError
            | Prim::ArrayHoleFault
            | Prim::CreateBuiltin(_)
            | Prim::ReadParam(_) => 0,
            Prim::Length
            | Prim::Head
            | Prim::Tail
            | Prim::ArrayBounds
            | Prim::ArrayElems
            | Prim::ListRange
            | Prim::ArrayFromBuffer
            | Prim::BufferFromArray
            | Prim::BufferFromDouble
            | Prim::ShowDouble
            | Prim::ShowInt
            | Prim::ShowInteger
            | Prim::IntegerTag
            | Prim::IntegerMagnitudeBytes
            | Prim::FaultPrim
            | Prim::NegateInt
            | Prim::NegateInteger
            | Prim::NegateDouble
            | Prim::AbsInt
            | Prim::AbsInteger
            | Prim::AbsDouble
            | Prim::SignumInt
            | Prim::SignumInteger
            | Prim::SignumDouble
            | Prim::NegateBuffer
            | Prim::AbsBuffer
            | Prim::SignumBuffer
            | Prim::RecipDouble
            | Prim::RecipBuffer
            | Prim::ToIntegerInt
            | Prim::ToIntegerInteger
            | Prim::FromIntegerInt
            | Prim::FromIntegerInteger
            | Prim::FromIntegerDouble
            | Prim::FromRationalDouble
            | Prim::FromIntegerBuffer
            | Prim::FromRationalBuffer
            | Prim::Fault
            | Prim::BufferUn(_)
            | Prim::BufferFill
            | Prim::CallForeign => 1,
            Prim::Cons
            | Prim::LazyCons
            | Prim::Map
            | Prim::Filter
            | Prim::ConcatMap
            | Prim::AppendList
            | Prim::ConcatString
            | Prim::ArrayFromList
            | Prim::ArrayIndexFlat
            | Prim::Gcd
            | Prim::RatioPercent
            | Prim::ArrayUpdate
            | Prim::AddInt
            | Prim::AddInteger
            | Prim::AddDouble
            | Prim::SubInt
            | Prim::SubInteger
            | Prim::SubDouble
            | Prim::MulInt
            | Prim::MulInteger
            | Prim::MulDouble
            | Prim::DivDouble
            | Prim::AddBuffer
            | Prim::SubBuffer
            | Prim::MulBuffer
            | Prim::DivBuffer
            | Prim::LtInt
            | Prim::LtInteger
            | Prim::LtDouble
            | Prim::LtChar
            | Prim::EqInt
            | Prim::EqInteger
            | Prim::EqDouble
            | Prim::EqChar
            | Prim::QuotInt
            | Prim::QuotInteger
            | Prim::RemInt
            | Prim::RemInteger
            | Prim::DivInt
            | Prim::DivInteger
            | Prim::ModInt
            | Prim::ModInteger
            | Prim::BufferCompare
            | Prim::Compare(_)
            | Prim::BufferBin(_)
            | Prim::BufferScan => 2,
            Prim::ArrayFromListChecked
            | Prim::ArrayAccum
            | Prim::ArraySeed
            | Prim::ArrayFromAssocs => 3,
            // `runST`/`runSTArray` take the ST computation directly (the region
            // token is supplied by the primitive itself); other effect
            // primitives take their source operands AND the threading token as
            // a final applied argument.
            Prim::RunST | Prim::RunSTArray => 1,
            Prim::Retry => 1,
            Prim::NewStRef
            | Prim::ReadStRef
            | Prim::NewTVar
            | Prim::ReadTVar
            | Prim::Atomically
            | Prim::GetArrayBounds
            | Prim::GetArrayElems
            | Prim::StreamMakeInput
            | Prim::StreamMakeOutput
            | Prim::StreamToList
            | Prim::StreamFromList
            | Prim::StreamRead
            | Prim::StreamUnread
            | Prim::StreamAtEnd
            | Prim::ForkIO => 2,
            Prim::WriteStRef
            | Prim::ModifyStRef
            | Prim::WriteTVar
            | Prim::OrElse
            | Prim::StreamWrite
            | Prim::StreamConnect
            | Prim::ReadArrayFlat
            | Prim::BufferFillEffect => 3,
            Prim::NewArrayFlat
            | Prim::NewArrayFromListFlat
            | Prim::WriteArrayFlat
            | Prim::ModifyArrayFlat
            | Prim::NewBuffer => 4,
        }
    }
}

/// A complete core program: the function table, declarations, fragments and the
/// synthetic array-hole fragment index.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CoreProgram {
    /// The ONE operation table.
    pub(crate) funcs: FuncTable,
    /// Every top-level declaration in core form.
    pub(crate) decls: Vec<CoreDecl>,
    /// Compiled fragments, indexed by `FuncKind::Closure::fragment`.
    pub(crate) fragments: Vec<CoreFragment>,
    /// The synthetic array-hole fragment, when lowering emitted one.
    pub(crate) array_hole_frag: Option<u32>,
    /// Whether the program was lowered under the lazy (`Mode::Complete`)
    /// model, i.e. whether call scratch may grow.
    pub(crate) suspends_calls: bool,
    /// Parameter names, parallel to `Prim::ReadParam` indices.
    pub(crate) param_names: Vec<String>,
}

impl CoreProgram {
    /// An empty core program (no declarations, fragments or functions): the
    /// baseline a caller builds a hand-made program or a symbol-only call on.
    pub(crate) fn empty() -> CoreProgram {
        CoreProgram {
            funcs: FuncTable::default(),
            decls: Vec::new(),
            fragments: Vec::new(),
            array_hole_frag: None,
            suspends_calls: false,
            param_names: Vec::new(),
        }
    }
}

impl CoreProgram {
    /// The declaration named `name`, if present.
    pub(crate) fn decl(&self, name: &str) -> Option<&CoreDecl> {
        self.decls.iter().find(|d| d.name == name)
    }

    /// The function-table entry for `id`.
    pub(crate) fn func(&self, id: FuncId) -> Option<&FuncDef> {
        self.funcs.get(id)
    }
}

#[cfg(test)]
mod stg_core_tests {
    use super::*;

    #[test]
    fn stg_core_constructs() {
        let func = FuncId::from(0);
        let block = CoreBlock {
            stmts: vec![StgStmt {
                dst: Some(1),
                op: StgOp::Call(func),
                args: vec![Atom::Lit(crate::ir::Lit::Int(1)), Atom::Reg(0)],
            }],
            term: Term::Case {
                scrut: Atom::Reg(1),
                alts: vec![crate::ir::Alt {
                    tag: Some(0),
                    target: 2,
                }],
            },
        };
        assert_eq!(block.stmts.len(), 1);
        assert!(matches!(block.term, Term::Case { .. }));
        let _ = CoreBlock::default();
    }

    #[test]
    fn stg_core_program_accessors() {
        use crate::backend::stg::ir::CoreProgram;
        let prog = CoreProgram {
            funcs: FuncTable::default(),
            decls: Vec::new(),
            fragments: Vec::new(),
            array_hole_frag: None,
            suspends_calls: false,
            param_names: Vec::new(),
        };
        assert!(prog.decl("main").is_none());
        assert!(prog.func(FuncId(0)).is_none());
    }

    #[test]
    fn every_old_op_maps_to_a_primitive_symbol() {
        for op in crate::ir::ValueBuiltinOp::all_for_test() {
            let prim = Prim::from_builtin(*op);
            assert!(!prim.symbol().is_empty(), "missing symbol for {op:?}");
        }
        for op in crate::ir::ValueEffectOp::all_for_test() {
            let prim = Prim::from_effect(*op);
            assert!(!prim.symbol().is_empty(), "missing symbol for {op:?}");
        }
    }
}
