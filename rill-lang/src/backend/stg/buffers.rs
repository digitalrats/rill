//! Leaf buffer builtins over `Value::Buffer(RegionHandle<T>)`.
//!
//! Every entry here is a symbol-keyed registry builtin: it receives
//! already-evaluated values and returns `PrimResult::Value` or a clean
//! `PrimResult::Fault`. There is no callback and no machine re-entry — a
//! buffer is a first-class value, so its operations are ordinary functions.

use num_bigint::BigInt;
use num_traits::ToPrimitive;
use rill_core::math::Transcendental;
use rill_core::memory::RegionHandle;

use crate::arena::{ArenaRef, Value};
use crate::backend::stg::prim;
use crate::backend::stg::runtime::PrimResult;
use crate::ir::Fault;
use crate::vm::Vm;

fn fault(message: impl Into<String>) -> PrimResult {
    PrimResult::Fault(Fault::User {
        message: message.into(),
    })
}

fn exhausted() -> Fault {
    Fault::Exhausted {
        what: "value arena capacity",
    }
}

/// Allocate one owned value, releasing its children on arena exhaustion.
fn alloc<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: Value<T>,
) -> Result<ArenaRef, Fault> {
    match vm.heap.arena.alloc(v) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            prim::drop_children(vm, &v);
            Err(exhausted())
        }
    }
}

/// Take a fresh sample page for the result buffer.
fn take_page<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
) -> Result<RegionHandle<T>, Fault> {
    vm.heap.page_pool.take().ok_or_else(|| Fault::User {
        message: "buffer page pool exhausted".into(),
    })
}

fn buffer_handle<T: Transcendental, const BUF: usize>(
    vm: &Vm<T, BUF>,
    r: ArenaRef,
) -> Option<RegionHandle<T>> {
    match vm.heap.arena.get(r) {
        Some(Value::Buffer(handle)) => Some(handle.clone()),
        _ => None,
    }
}

/// The live sample count shared by buffer kernels.
fn live_len<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>, a: &RegionHandle<T>) -> usize {
    vm.heap.block_len.min(BUF).min(a.len())
}

/// Read a numeric scalar as `f64`: lifted `Double`, machine `Int`, or exact
/// `Integer`.
fn numeric_f64<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>, r: ArenaRef) -> Option<f64> {
    if let Some(f) = prim::lifted_double(&vm.heap.arena, r) {
        return Some(f);
    }
    let big = prim::lifted_big(&vm.heap.arena, r)?;
    big.to_f64()
}

/// Read a `Ratio` (a two-field product of integral values) as `f64`.
fn rational_f64<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>, r: ArenaRef) -> Option<f64> {
    let fields: Vec<ArenaRef> = match vm.heap.arena.get(r) {
        Some(Value::Sum(_, fields)) if fields.len() == 2 => fields.clone(),
        _ => return None,
    };
    let num = prim::lifted_big(&vm.heap.arena, fields[0])?;
    let den = prim::lifted_big(&vm.heap.arena, fields[1])?;
    if den == BigInt::ZERO {
        return None;
    }
    Some(num.to_f64()? / den.to_f64()?)
}

fn filled<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, sample: f64) -> PrimResult {
    let mut out = match take_page(vm) {
        Ok(p) => p,
        Err(f) => return PrimResult::Fault(f),
    };
    let value = T::from_f64(sample);
    let n = vm.heap.block_len.min(BUF).min(out.len());
    out.with_data_mut(|b| b[..n].fill(value));
    match alloc(vm, Value::Buffer(out)) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

fn signum_sample<T: Transcendental>(x: T) -> T {
    if x < T::ZERO {
        T::ZERO - T::ONE
    } else if x > T::ZERO {
        T::ONE
    } else {
        x
    }
}

enum UnaryBuffer {
    Negate,
    Abs,
    Signum,
    Recip,
}

fn unary<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
    op: UnaryBuffer,
) -> PrimResult {
    let Some(&ar) = args.first() else {
        return fault("a unary buffer operation needs an operand");
    };
    let Some(src) = buffer_handle(vm, ar) else {
        return fault("buffer operand is not a buffer value");
    };
    let mut out = match take_page(vm) {
        Ok(p) => p,
        Err(f) => return PrimResult::Fault(f),
    };
    let n = live_len(vm, &src).min(out.len());
    let mut scratch = [T::ZERO; BUF];
    src.with_data(|s| scratch[..n].copy_from_slice(&s[..n]));
    out.with_data_mut(|b| match op {
        UnaryBuffer::Negate => {
            for (o, &x) in b[..n].iter_mut().zip(scratch[..n].iter()) {
                *o = T::ZERO - x;
            }
        }
        UnaryBuffer::Abs => {
            for (o, &x) in b[..n].iter_mut().zip(scratch[..n].iter()) {
                *o = x.abs();
            }
        }
        UnaryBuffer::Signum => {
            for (o, &x) in b[..n].iter_mut().zip(scratch[..n].iter()) {
                *o = signum_sample(x);
            }
        }
        UnaryBuffer::Recip => {
            for (o, &x) in b[..n].iter_mut().zip(scratch[..n].iter()) {
                *o = T::ONE / x;
            }
        }
    });
    match alloc(vm, Value::Buffer(out)) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

fn add_slices<T: Transcendental>(out: &mut [T], rhs: &[T]) {
    crate::buffer_math::add_into(out, rhs);
}

fn sub_slices<T: Transcendental>(out: &mut [T], rhs: &[T]) {
    crate::buffer_math::sub_into(out, rhs);
}

fn mul_slices<T: Transcendental>(out: &mut [T], rhs: &[T]) {
    crate::buffer_math::mul_into(out, rhs);
}

fn div_slices<T: Transcendental>(out: &mut [T], rhs: &[T]) {
    crate::buffer_math::div_into(out, rhs);
}

fn binary<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
    op: fn(&mut [T], &[T]),
) -> PrimResult {
    let (Some(&ar), Some(&br)) = (args.first(), args.get(1)) else {
        return fault("a binary buffer operation needs two operands");
    };
    let (Some(a), Some(b)) = (buffer_handle(vm, ar), buffer_handle(vm, br)) else {
        return fault("buffer operand is not a buffer value");
    };
    let mut out = match take_page(vm) {
        Ok(p) => p,
        Err(f) => return PrimResult::Fault(f),
    };
    let n = live_len(vm, &a).min(b.len()).min(out.len());
    let mut sa = [T::ZERO; BUF];
    let mut sb = [T::ZERO; BUF];
    a.with_data(|s| sa[..n].copy_from_slice(&s[..n]));
    b.with_data(|s| sb[..n].copy_from_slice(&s[..n]));
    out.with_data_mut(|o| {
        o[..n].copy_from_slice(&sa[..n]);
        op(&mut o[..n], &sb[..n]);
    });
    match alloc(vm, Value::Buffer(out)) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

fn atan2_binary<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    let (Some(&ar), Some(&br)) = (args.first(), args.get(1)) else {
        return fault("`atan2` expects 2 arguments");
    };
    let (Some(a), Some(b)) = (buffer_handle(vm, ar), buffer_handle(vm, br)) else {
        return fault("buffer operand is not a buffer value");
    };
    let mut out = match take_page(vm) {
        Ok(p) => p,
        Err(f) => return PrimResult::Fault(f),
    };
    let n = live_len(vm, &a).min(b.len()).min(out.len());
    let mut sa = [T::ZERO; BUF];
    let mut sb = [T::ZERO; BUF];
    a.with_data(|s| sa[..n].copy_from_slice(&s[..n]));
    b.with_data(|s| sb[..n].copy_from_slice(&s[..n]));
    out.with_data_mut(|o| {
        for i in 0..n {
            o[i] = sa[i].atan2(sb[i]);
        }
    });
    match alloc(vm, Value::Buffer(out)) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

fn smooth<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    let (Some(&xr), Some(&msr), Some(&srr)) = (args.first(), args.get(1), args.get(2)) else {
        return fault("smooth expects 3 arguments");
    };
    let Some(src) = buffer_handle(vm, xr) else {
        return fault("smooth signal argument must be a Buffer");
    };
    let (Some(ms), Some(sr)) = (numeric_f64(vm, msr), numeric_f64(vm, srr)) else {
        return fault("smooth expects numeric time constant and sample rate");
    };
    let mut out = match take_page(vm) {
        Ok(p) => p,
        Err(f) => return PrimResult::Fault(f),
    };
    let n = live_len(vm, &src).min(out.len());
    // Coefficient `a = 1 - exp(-1 / max((ms / 1000) * sr, 0))`, computed in
    // the sample type exactly like the old emitted operation sequence.
    let tau = T::from_f64(ms) / T::from_f64(1000.0);
    let tau_sr = tau * T::from_f64(sr);
    let den = if tau_sr > T::ZERO { tau_sr } else { T::ZERO };
    let decay = (T::from_f64(-1.0) / den).exp();
    let a = T::ONE - decay;
    let mut scratch = [T::ZERO; BUF];
    src.with_data(|s| scratch[..n].copy_from_slice(&s[..n]));
    out.with_data_mut(|o| {
        let mut prev = T::ZERO;
        for i in 0..n {
            prev = prev + a * (scratch[i] - prev);
            o[i] = prev;
        }
    });
    match alloc(vm, Value::Buffer(out)) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

fn buffer_compare<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    let (Some(&ar), Some(&br)) = (args.first(), args.get(1)) else {
        return fault("bufferCompare needs two operands");
    };
    let (Some(a), Some(b)) = (buffer_handle(vm, ar), buffer_handle(vm, br)) else {
        return fault("buffer operand is not a buffer value");
    };
    let mut tag = 1u32; // EQ
    a.with_data(|xs| {
        b.with_data(|ys| {
            for (x, y) in xs.iter().zip(ys.iter()) {
                let c = x.to_f64().total_cmp(&y.to_f64());
                if c != std::cmp::Ordering::Equal {
                    tag = if c == std::cmp::Ordering::Less { 0 } else { 2 };
                    return;
                }
            }
            tag = match xs.len().cmp(&ys.len()) {
                std::cmp::Ordering::Less => 0,
                std::cmp::Ordering::Equal => 1,
                std::cmp::Ordering::Greater => 2,
            };
        });
    });
    match alloc(vm, Value::Sum(tag, Vec::new())) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

fn array_from_buffer<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    let Some(&ar) = args.first() else {
        return fault("arrayFromBuffer: operand is not a buffer");
    };
    let Some(buf) = buffer_handle(vm, ar) else {
        return fault("buffer operand is not a buffer value");
    };
    let n = vm.heap.block_len.min(BUF).min(buf.len());
    if n == 0 {
        return fault("arrayFromBuffer: empty buffer");
    }
    let mut scratch = [T::ZERO; BUF];
    buf.with_data(|s| scratch[..n].copy_from_slice(&s[..n]));
    let mut elems: Vec<ArenaRef> = Vec::with_capacity(n);
    for sample in &scratch[..n] {
        match prim::alloc_double(vm, sample.to_f64()) {
            Ok(r) => elems.push(r),
            Err(f) => {
                for e in elems {
                    vm.heap.arena.drop_ref(e);
                }
                return PrimResult::Fault(f);
            }
        }
    }
    let hash = match alloc(vm, Value::ArrayHash { elems }) {
        Ok(r) => r,
        Err(f) => return PrimResult::Fault(f),
    };
    let mut fields = Vec::with_capacity(4);
    for v in [0i64, n as i64 - 1, n as i64] {
        match prim::alloc_int(vm, v) {
            Ok(r) => fields.push(r),
            Err(f) => {
                for r in fields {
                    vm.heap.arena.drop_ref(r);
                }
                vm.heap.arena.drop_ref(hash);
                return PrimResult::Fault(f);
            }
        }
    }
    fields.push(hash);
    match alloc(vm, Value::Sum(0, fields)) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

fn buffer_from_array<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    let Some(&ar) = args.first() else {
        return fault("bufferFromArray: operand is not an array");
    };
    let hash_ref = match vm.heap.arena.get(ar) {
        Some(Value::Sum(0, fields)) if fields.len() == 4 => fields[3],
        _ => return fault("bufferFromArray: operand is not an array"),
    };
    let elems = match vm.heap.arena.get(hash_ref) {
        Some(Value::ArrayHash { elems }) => elems.clone(),
        _ => return fault("bufferFromArray: operand is not an array"),
    };
    if elems.len() > BUF {
        return fault("bufferFromArray: array exceeds the buffer capacity");
    }
    let mut scratch = [T::ZERO; BUF];
    for (i, &r) in elems.iter().enumerate() {
        match prim::un_double(&vm.heap.arena, r) {
            Some(f) => scratch[i] = T::from_f64(f),
            None => return fault("bufferFromArray: array element is not a Double"),
        }
    }
    let mut out = match take_page(vm) {
        Ok(p) => p,
        Err(f) => return PrimResult::Fault(f),
    };
    let n = vm.heap.block_len.min(BUF).min(out.len());
    out.with_data_mut(|b| {
        let copy = elems.len().min(n);
        b[..copy].copy_from_slice(&scratch[..copy]);
        if copy < n {
            b[copy..n].fill(T::ZERO);
        }
    });
    match alloc(vm, Value::Buffer(out)) {
        Ok(r) => PrimResult::Value(r),
        Err(f) => PrimResult::Fault(f),
    }
}

/// Run one buffer-family symbol. Returns `None` for symbols outside this family.
pub(crate) fn run_symbol<T: Transcendental, const BUF: usize>(
    symbol: &str,
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> Option<PrimResult> {
    Some(match symbol {
        "__negate_buffer" => unary(vm, args, UnaryBuffer::Negate),
        "__abs_buffer" => unary(vm, args, UnaryBuffer::Abs),
        "__signum_buffer" => unary(vm, args, UnaryBuffer::Signum),
        "__recip_buffer" => unary(vm, args, UnaryBuffer::Recip),
        "__add_buffer" | "bufferAdd" => binary(vm, args, add_slices::<T>),
        "__sub_buffer" | "bufferSub" => binary(vm, args, sub_slices::<T>),
        "__mul_buffer" | "bufferMul" => binary(vm, args, mul_slices::<T>),
        "__div_buffer" | "bufferDiv" => binary(vm, args, div_slices::<T>),
        "smooth" => smooth(vm, args),
        "atan2" => atan2_binary(vm, args),
        "__from_integer_buffer" => {
            let Some(&a) = args.first() else {
                return Some(fault("a buffer literal needs a numeric operand"));
            };
            match numeric_f64(vm, a) {
                Some(f) => filled(vm, f),
                None => fault("a buffer literal needs a numeric operand"),
            }
        }
        "__from_rational_buffer" => {
            let Some(&a) = args.first() else {
                return Some(fault("a buffer literal needs a numeric operand"));
            };
            match rational_f64(vm, a) {
                Some(f) => filled(vm, f),
                None => fault("a buffer literal needs a numeric operand"),
            }
        }
        "bufferFromDouble" => {
            let Some(&a) = args.first() else {
                return Some(fault("bufferFromDouble: operand is not a scalar"));
            };
            match numeric_f64(vm, a) {
                Some(f) => filled(vm, f),
                None => fault("bufferFromDouble: operand is not a scalar"),
            }
        }
        "bufferCompare" => buffer_compare(vm, args),
        "arrayFromBuffer" => array_from_buffer(vm, args),
        "bufferFromArray" => buffer_from_array(vm, args),
        _ => return None,
    })
}
