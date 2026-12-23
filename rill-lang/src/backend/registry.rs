//! The symbol-keyed builtin registry.
//!
//! EVERY language primitive and compiler builtin is identified by its SYMBOL
//! (`` `__add_int` ``, `map`, `runST`, …). This module is the ONE place that
//! states, per symbol:
//!
//! * its ARITY (how many arguments it consumes before running);
//! * its CAPABILITY CLASS ([`Capabilities::Pure`] vs [`Capabilities::Env`] —
//!   whether the entry may touch I/O, the world, parameters or state);
//! * how to RUN it ([`invoke`], returning the uniform [`PrimResult`] outcome).
//!
//! During the migration from the old operation enums, entries whose execution
//! has not moved here yet are delegated to [`legacy_prim`] and the STG
//! primitive interpreter (`stg::prim::run`); that bridge is removed once every
//! family is registry-backed.

use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, HostOpaque, Value};
use crate::backend::stg::ir::{CoreProgram, Prim};
use crate::backend::stg::prim;
use crate::backend::stg::runtime::PrimResult;
use crate::ffi::{HostArg, HostCall, HostResult, WorldIo};
use crate::ir::Fault;
use crate::vm::Vm;

/// Re-export of the shared capability class.
pub(crate) use crate::ffi::Capabilities;

/// One registry entry's metadata.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BuiltinMeta {
    /// The canonical symbol (the key in the registry).
    pub symbol: &'static str,
    /// Number of arguments the entry consumes before it runs.
    pub arity: usize,
    /// Which capability class the entry belongs to.
    pub capabilities: Capabilities,
}

/// Which program image supplies the metadata an entry may read (parameter
/// names, fragment/hole tables); built by each backend from its own artifact.
#[derive(Clone, Copy)]
pub(crate) enum ProgramView<'a> {
    /// The STG core program (the new backend).
    Core(&'a CoreProgram),
    /// The legacy IR (the recursive interpreter).
    Legacy(&'a crate::ir::Ir),
}

impl<'a> ProgramView<'a> {
    /// The core-program metadata this view supplies. A symbol-only entry that
    /// reads no program metadata (numeric/comparison/show/fault) needs none,
    /// so the legacy view builds a core program lazily only for the entries
    /// that ask for one.
    fn core(self) -> std::borrow::Cow<'a, CoreProgram> {
        match self {
            ProgramView::Core(prog) => std::borrow::Cow::Borrowed(prog),
            ProgramView::Legacy(_) => std::borrow::Cow::Owned(CoreProgram::empty()),
        }
    }

    /// The name of the program parameter at `idx`, from either backend's
    /// program image.
    fn param_name(&self, idx: usize) -> Option<&str> {
        match self {
            ProgramView::Core(prog) => prog.param_names.get(idx).map(String::as_str),
            ProgramView::Legacy(ir) => ir.params.get(idx).map(|p| p.name.as_str()),
        }
    }
}

/// The static builtin table: one entry per compiler primitive symbol.
///
/// Symbols are UNIQUE (a metadata test pins this), so `meta` is a single scan;
/// the table is modest and this keeps every entry in one readable place.
const BUILTINS: &[BuiltinMeta] = &[
    BuiltinMeta {
        symbol: ":",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "[]",
        arity: 0,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__abs_buffer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__abs_double",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__abs_int",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__abs_integer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__add_buffer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__add_double",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__add_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__add_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__append_list",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__concat_string",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__div_buffer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__div_double",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__div_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__div_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__eq_char",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__eq_double",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__eq_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__eq_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__fault",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__from_integer_buffer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__from_integer_double",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__from_integer_int",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__from_integer_integer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__from_rational_buffer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__from_rational_double",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__gcd",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__integer_magnitude_bytes",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__integer_tag",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__lt_char",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__lt_double",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__lt_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__lt_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__mod_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__mod_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__mul_buffer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__mul_double",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__mul_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__mul_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__negate_buffer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__negate_double",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__negate_int",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__negate_integer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__quot_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__quot_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__ratio_percent",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__recip_buffer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__recip_double",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__rem_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__rem_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__show_double",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__show_int",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__show_integer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__signum_buffer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__signum_double",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__signum_int",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__signum_integer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__sub_buffer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__sub_double",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__sub_int",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__sub_integer",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__to_integer_int",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__to_integer_integer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayAccum",
        arity: 3,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayBounds",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayElems",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayFromAssocs",
        arity: 3,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayFromBuffer",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayFromList",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayFromListChecked",
        arity: 3,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayIndexFlat",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arraySeed",
        arity: 3,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "arrayUpdate",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "atEnd",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "atomically",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__mk_unboxed_tuple2",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__unbox2_first",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__unbox2_second",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__io_enter",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__io_exit",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__new_state",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__close_state",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__close_starray",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__new_st_ref",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__read_st_ref",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__write_st_ref",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__new_array_flat",
        arity: 4,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__read_array_flat",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__write_array_flat",
        arity: 4,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__get_array_bounds",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__get_array_elems",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__new_st_buffer",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__buffer_fill_in_place",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__new_tvar",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__read_tvar",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__write_tvar",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stm_retry",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stm_retry_flag",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stm_write_mark",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stm_clear_retry",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stm_begin_attempt",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stm_end_attempt",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__fork_io",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_new_input",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_append",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_is_source",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_is_sink",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_has_pushback",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_source_eof",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_source_action",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_source_result",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_pop_pushback",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_read_direct",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_at_end_direct",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_unread",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_write_direct",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_make_input",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_make_output",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_sink_handler",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_sink_closed",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__stream_sink_mark",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "__array_hole",
        arity: 0,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__non_exhaustive",
        arity: 0,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "__cmp_eq",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "bufferAdd",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "bufferSub",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "bufferMul",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "bufferDiv",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "smooth",
        arity: 3,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "atan2",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "bufferCompare",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "bufferFillInPlace",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "bufferFromArray",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "bufferFromDouble",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "concatMap",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "connect",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "filter",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "forkIO",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "fromList",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "getBounds",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "getElems",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "head",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "listRange",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "makeInputStream",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "makeOutputStream",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "map",
        arity: 2,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "modifyArrayFlat",
        arity: 4,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "modifySTRef",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "newArrayFlat",
        arity: 4,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "newArrayFromListFlat",
        arity: 4,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "newBuffer",
        arity: 4,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "newSTRef",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "newTVar",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "orElse",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "read",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "readAll",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "readArrayFlat",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "readSTRef",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "readTVar",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "retry",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "runST",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "runSTArray",
        arity: 1,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "tail",
        arity: 1,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "unread",
        arity: 2,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "write",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "writeArrayFlat",
        arity: 4,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "writeSTRef",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "writeTVar",
        arity: 3,
        capabilities: Capabilities::Env,
    },
    BuiltinMeta {
        symbol: "stdout",
        arity: 0,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "stderr",
        arity: 0,
        capabilities: Capabilities::Pure,
    },
    BuiltinMeta {
        symbol: "stdin",
        arity: 0,
        capabilities: Capabilities::Pure,
    },
];

/// Look up one builtin entry by symbol.
pub(crate) fn meta(symbol: &str) -> Option<&'static BuiltinMeta> {
    BUILTINS.iter().find(|m| m.symbol == symbol)
}

/// Every registered builtin entry.
pub(crate) fn all_meta() -> &'static [BuiltinMeta] {
    BUILTINS
}

/// Run one builtin symbol with evaluated argument values.
///
/// An unknown symbol is a clean user fault naming the symbol. The entries
/// migrated into this module's own numeric/show/comparison/fault arms run
/// here; every other family is temporarily delegated to the STG primitive
/// interpreter through [`legacy_prim`] (the migration bridge).
pub(crate) fn invoke<T: Transcendental, const BUF: usize>(
    symbol: &str,
    prog: ProgramView<'_>,
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    if symbol == "[]" {
        return prim::alloc_nil_ctor(vm);
    }
    // `__read_param:<idx>` reads a named control parameter at execution time.
    if let Some(rest) = symbol.strip_prefix("__read_param:") {
        let idx = rest.parse::<usize>().unwrap_or(usize::MAX);
        let value = prog
            .param_name(idx)
            .map(|name| match vm.world.param_value(name) {
                rill_core::traits::ParamValue::Float(f) => f as f64,
                rill_core::traits::ParamValue::Int(i) => i as f64,
                _ => 0.0,
            })
            .unwrap_or(0.0);
        return match prim::alloc_double(vm, value) {
            Ok(r) => PrimResult::Value(r),
            Err(f) => PrimResult::Fault(f),
        };
    }
    // The fault kernels take a `[Char]` message that may be a lazy chain; read
    // its host text by forcing every node with the backend that owns the heap.
    if symbol == "__fault" || symbol == "__error_fault" {
        let Some(&r) = args.first() else {
            return PrimResult::Fault(Fault::User {
                message: "error".to_string(),
            });
        };
        let msg = match prog {
            ProgramView::Core(core) => prim::text_of_forcing(core, vm, r),
            ProgramView::Legacy(ir) => {
                let mut drops = std::mem::take(&mut vm.machine.drops_scratch);
                let out = crate::backend::interp::chain_to_text(ir, vm, r, &mut drops);
                for d in drops.drain(..) {
                    vm.heap.arena.drop_ref(d);
                }
                vm.machine.drops_scratch = drops;
                out
            }
        };
        return PrimResult::Fault(Fault::User {
            message: msg.unwrap_or_else(|| "error".to_string()),
        });
    }
    // The numeric, comparison, conversion, show, integer and fault entries
    // have moved into the symbol-dispatched implementation; every other family
    // is temporarily delegated to the STG primitive interpreter through
    // [`legacy_prim`] (the migration bridge).
    if let Some(out) = prim::run_symbol(symbol, vm, args) {
        return out;
    }
    if let Some(out) = crate::backend::stg::buffers::run_symbol(symbol, vm, args) {
        return out;
    }
    if let Some(out) = crate::backend::stg::state::run_symbol(symbol, prog, vm, args) {
        return out;
    }
    if let Some(out) = invoke_host_entry(symbol, vm, args) {
        return out;
    }
    if let Some(p) = legacy_prim(symbol) {
        let core = prog.core();
        return prim::run(&core, vm, &p, args);
    }
    if meta(symbol).is_some() || symbol.starts_with("__ctor#") {
        PrimResult::Fault(Fault::User {
            message: format!("builtin symbol `{symbol}` has no implementation yet"),
        })
    } else if vm.world.config.ffi.is_some() {
        PrimResult::Fault(Fault::User {
            message: format!("foreign built-in '{symbol}' is not registered"),
        })
    } else {
        PrimResult::Fault(Fault::User {
            message: format!("unknown builtin symbol `{symbol}`"),
        })
    }
}

/// The explicit arity of a host entry registered in the world's FFI registry.
pub(crate) fn host_arity<T: Transcendental, const BUF: usize>(
    symbol: &str,
    vm: &Vm<T, BUF>,
) -> Option<usize> {
    vm.world.config.ffi.as_ref()?.host_arity(symbol)
}

/// Invoke a host entry from the world's [`ForeignRegistry`](crate::ffi::ForeignRegistry)
/// with its explicit capability context, converting the result into an ordinary
/// arena value.
fn invoke_host_entry<T: Transcendental, const BUF: usize>(
    symbol: &str,
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> Option<PrimResult> {
    if !vm
        .world
        .config
        .ffi
        .as_ref()
        .is_some_and(|ffi| ffi.is_host_entry(symbol))
    {
        return None;
    }
    let mut host_args: Vec<HostArg<T>> = Vec::with_capacity(args.len());
    for &r in args {
        match vm.heap.arena.get(r) {
            Some(Value::Buffer(h)) => host_args.push(HostArg::Buffer(h.clone())),
            Some(Value::HostOpaque(h)) => host_args.push(HostArg::Opaque(h.0.clone())),
            _ => {
                if let Some(d) = prim::un_double(&vm.heap.arena, r) {
                    host_args.push(HostArg::Scalar(d));
                } else if let Some(i) = prim::un_int(&vm.heap.arena, r) {
                    host_args.push(HostArg::Scalar(i as f64));
                } else {
                    return Some(PrimResult::Fault(Fault::User {
                        message: format!(
                            "host entry `{symbol}` received an unsupported argument value"
                        ),
                    }));
                }
            }
        }
    }
    let ffi = vm.world.config.ffi.take();
    let Some(ffi_ref) = ffi.as_ref() else {
        return None;
    };
    let capabilities = ffi_ref
        .host_capabilities(symbol)
        .unwrap_or(Capabilities::Pure);
    let result = {
        let Vm { heap, world, .. } = vm;
        let mut io = if capabilities == Capabilities::Env {
            Some(WorldIo {
                stdout: &mut world.stdout,
                stderr: &mut world.stderr,
            })
        } else {
            None
        };
        let memory = if capabilities == Capabilities::Env {
            Some(&mut heap.page_pool)
        } else {
            None
        };
        let call = HostCall {
            args: &host_args,
            params: &world.params,
            memory,
            io: io.as_mut(),
            capabilities,
        };
        ffi_ref.invoke_host(symbol, call)
    };
    vm.world.config.ffi = ffi;
    let result = result?;
    Some(match result {
        Ok(HostResult::Scalar(v)) => match prim::alloc_double(vm, v) {
            Ok(r) => PrimResult::Value(r),
            Err(f) => PrimResult::Fault(f),
        },
        Ok(HostResult::Buffer(handle)) => match vm.heap.arena.alloc(Value::Buffer(handle)) {
            Ok(r) => PrimResult::Value(r),
            Err((_, v)) => {
                prim::drop_children(vm, &v);
                PrimResult::Fault(Fault::Exhausted {
                    what: "value arena capacity",
                })
            }
        },
        Ok(HostResult::Opaque(arc)) => {
            match vm.heap.arena.alloc(Value::HostOpaque(HostOpaque(arc))) {
                Ok(r) => PrimResult::Value(r),
                Err((_, v)) => {
                    prim::drop_children(vm, &v);
                    PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        Ok(HostResult::Builtin(mut algo)) => {
            rill_core::traits::Algorithm::init(algo.as_mut(), vm.world.params.sample_rate);
            let id = vm.world.builtins.len() as u32;
            let refs = crate::arena::BuiltinRefCount::fresh();
            vm.world.builtins.push(Some(crate::program::BuiltinInst {
                algo,
                refs: refs.clone(),
            }));
            if let Some(region) = vm.heap.regions.last_mut() {
                region.builtins.push(id);
            }
            match vm.heap.arena.alloc(Value::Builtin { instance: id, refs }) {
                Ok(r) => PrimResult::Value(r),
                Err((_, v)) => {
                    prim::drop_children(vm, &v);
                    PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        Err(f) => PrimResult::Fault(f),
    })
}

/// Temporary bridge for the families not yet migrated into this module: maps a
/// symbol back to the STG primitive it used to be (removed in the final task).
pub(crate) fn legacy_prim(symbol: &str) -> Option<Prim> {
    if let Some(op) = crate::ir::ValueBuiltinOp::of_name(symbol) {
        return Some(Prim::from_builtin(op));
    }
    if let Some(op) = crate::ir::effect_op_of(symbol) {
        return Some(Prim::from_effect(op));
    }
    if symbol == ":" || symbol == "[]" {
        return None;
    }
    None
}

/// Argument demand policy for a builtin symbol: `true` forces that argument to
/// WHNF before the leaf runs, `false` passes the argument value as-is.
pub(crate) fn demand_mask(symbol: &str, arity: usize) -> Vec<bool> {
    if let Some(m) = crate::backend::stg::state::demand_mask(symbol, arity) {
        return m;
    }
    if symbol == ":" || symbol == "[]" || symbol.starts_with("__ctor#") {
        return vec![false; arity];
    }
    vec![true; arity]
}
