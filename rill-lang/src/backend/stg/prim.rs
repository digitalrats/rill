//! Primitive implementations for the STG runtime.
//!
//! Each arm is a pure runtime function over `(CoreProgram, Vm)` returning a
//! [`PrimResult`]: a value or a fault.

use num_bigint::BigInt;
use num_traits::ToPrimitive;
use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, ThunkState, Value};
use crate::backend::stg::ir::{CoreProgram, FuncId, Prim};
use crate::backend::stg::runtime::PrimResult;
use crate::ir::Fault;
use crate::vm::Vm;

/// The result of allocating a constructor value.
pub(crate) fn alloc_sum<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    tag: u32,
    fields: Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let mut owned = Vec::with_capacity(fields.len());
    for f in &fields {
        match vm.heap.arena.copy(*f) {
            Ok(c) => owned.push(c),
            Err(_) => {
                for c in owned {
                    vm.heap.arena.drop_ref(c);
                }
                return None;
            }
        }
    }
    match vm.heap.arena.alloc(Value::Sum(tag, owned)) {
        Ok(r) => Some(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            None
        }
    }
}

/// Release the children of an owned `Value` (used when an arena allocation is
/// refused).
pub(crate) fn drop_children<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: &Value<T>,
) {
    match v {
        Value::Sum(_, fields) => {
            for f in fields {
                vm.heap.arena.drop_ref(*f);
            }
        }
        Value::Callable { env, arg, cell, .. } => {
            vm.heap.arena.drop_ref(*env);
            if let Some(a) = arg {
                vm.heap.arena.drop_ref(*a);
            }
            if let Some(c) = cell {
                vm.heap.arena.drop_ref(*c);
            }
        }
        Value::BuiltinCallable { env, cell, .. } | Value::StgPrim { env, cell, .. } => {
            vm.heap.arena.drop_ref(*env);
            if let Some(c) = cell {
                vm.heap.arena.drop_ref(*c);
            }
        }
        Value::Map { pairs } => {
            for (k, val) in pairs {
                vm.heap.arena.drop_ref(*k);
                vm.heap.arena.drop_ref(*val);
            }
        }
        Value::Set { elems } => {
            for e in elems {
                vm.heap.arena.drop_ref(*e);
            }
        }
        Value::Array { bounds, elems } => {
            vm.heap.arena.drop_ref(*bounds);
            for e in elems {
                vm.heap.arena.drop_ref(*e);
            }
        }
        Value::UnboxedTuple1(a) => vm.heap.arena.drop_ref(*a),
        Value::UnboxedTuple2(a, b) => {
            vm.heap.arena.drop_ref(*a);
            vm.heap.arena.drop_ref(*b);
        }
        Value::UnboxedTuple3(a, b, c) => {
            vm.heap.arena.drop_ref(*a);
            vm.heap.arena.drop_ref(*b);
            vm.heap.arena.drop_ref(*c);
        }
        Value::ArrayHash { elems } | Value::MutableArrayHash { elems, .. } => {
            for e in elems {
                vm.heap.arena.drop_ref(*e);
            }
        }
        Value::ThunkCell(ThunkState::Forced(r)) => vm.heap.arena.drop_ref(*r),
        Value::Cons(h, t) => {
            vm.heap.arena.drop_ref(*h);
            vm.heap.arena.drop_ref(*t);
        }
        _ => {}
    }
}

/// Share an arena ref into a fresh owned claim.
pub(crate) fn copy_owned<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Result<ArenaRef, Fault> {
    vm.heap.arena.copy(r).map_err(|_| Fault::Exhausted {
        what: "value arena capacity",
    })
}

/// Build a `Sum(0, fields)` argument record for a curried callable.
pub(crate) fn make_env<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    fields: &[ArenaRef],
) -> Result<ArenaRef, Fault> {
    let owned: Vec<ArenaRef> = fields
        .iter()
        .filter_map(|r| vm.heap.arena.copy(*r).ok())
        .collect();
    if owned.len() != fields.len() {
        for c in owned {
            vm.heap.arena.drop_ref(c);
        }
        return Err(Fault::Exhausted {
            what: "value arena capacity",
        });
    }
    match vm.heap.arena.alloc(Value::Sum(0, owned)) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Build a curried primitive callable value.
pub(crate) fn make_prim_closure<T: Transcendental, const BUF: usize>(
    _prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    func: FuncId,
    args: &[ArenaRef],
) -> PrimResult {
    let env = match make_env(vm, args) {
        Ok(e) => e,
        Err(f) => return PrimResult::Fault(f),
    };
    match vm.heap.arena.alloc(Value::StgPrim {
        func: func.0,
        env,
        arg: None,
        cell: None,
    }) {
        Ok(r) => PrimResult::Value(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Build a closure (or a thunk when `lazy`) over a fragment and its captures.
pub(crate) fn make_closure<T: Transcendental, const BUF: usize>(
    _prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    fragment: u32,
    lazy: bool,
    captures: &[ArenaRef],
) -> PrimResult {
    let env = match make_env(vm, captures) {
        Ok(e) => e,
        Err(f) => return PrimResult::Fault(f),
    };
    let cell = if lazy {
        match vm.heap.arena.alloc(Value::ThunkCell(ThunkState::Unforced)) {
            Ok(c) => Some(c),
            Err(_) => {
                vm.heap.arena.drop_ref(env);
                return PrimResult::Fault(Fault::Exhausted {
                    what: "value arena capacity",
                });
            }
        }
    } else {
        None
    };
    match vm.heap.arena.alloc(Value::Callable {
        fragment,
        env,
        arg: None,
        cell,
    }) {
        Ok(r) => PrimResult::Value(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Build a `Sum(tag, fields)` constructor value.
pub(crate) fn run_sum_ctor<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    tag: u32,
    args: &[ArenaRef],
) -> PrimResult {
    match alloc_sum(vm, tag, args.to_vec()) {
        Some(r) => PrimResult::Value(r),
        None => PrimResult::Fault(Fault::Exhausted {
            what: "value arena capacity",
        }),
    }
}

/// Build the empty list `[]` (the `[]` constructor function).
pub(crate) fn alloc_nil_ctor<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
) -> PrimResult {
    match vm.heap.arena.alloc(Value::Nil) {
        Ok(r) => PrimResult::Value(r),
        Err(_) => PrimResult::Fault(Fault::Exhausted {
            what: "value arena capacity",
        }),
    }
}

/// Build the list cons `(:)`: `Value::Cons(head, tail)` WITHOUT forcing head
/// or tail — the tail field holds a thunk, which is what makes infinite
/// sequences representable.
pub(crate) fn alloc_cons_ctor<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    let (Some(&h), Some(&t)) = (args.first(), args.get(1)) else {
        return PrimResult::Fault(Fault::User {
            message: "`:` needs two arguments".into(),
        });
    };
    let hc = match copy_owned(vm, h) {
        Ok(c) => c,
        Err(f) => return PrimResult::Fault(f),
    };
    let tc = match copy_owned(vm, t) {
        Ok(c) => c,
        Err(f) => {
            vm.heap.arena.drop_ref(hc);
            return PrimResult::Fault(f);
        }
    };
    match vm.heap.arena.alloc(Value::Cons(hc, tc)) {
        Ok(r) => PrimResult::Value(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Allocate an unlifted `Int#` leaf (a literal atom's value).
fn alloc_int_leaf<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: i64,
) -> Result<ArenaRef, Fault> {
    vm.heap
        .arena
        .alloc(Value::IntHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })
}

/// Allocate a lifted `Int` (`I# Int#`).
pub(crate) fn alloc_int<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: i64,
) -> Result<ArenaRef, Fault> {
    let payload = vm
        .heap
        .arena
        .alloc(Value::IntHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })?;
    match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Read an `Int#`-tracked operand: a lifted `Int` or bare `Int#`.
pub(crate) fn lifted_i64<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<i64> {
    un_int(arena, r)
}

/// Read a `BigInt` from an `Integer` sum or a bare `Int#` payload.
pub(crate) fn lifted_big<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<BigInt> {
    if let Some(i) = un_int(arena, r) {
        return Some(BigInt::from(i));
    }
    un_integer(arena, r)
}

/// Read a `Double` from a lifted `Double` or bare `Double#`.
pub(crate) fn lifted_double<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<f64> {
    un_double(arena, r)
}

/// Read a `Char` code point from a lifted `Char` or bare payload.
pub(crate) fn lifted_char<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<u32> {
    un_char(arena, r)
}

/// An `Integer` as a correctly rounded `f64` via its decimal text.
pub(crate) fn integer_to_f64(v: &BigInt) -> f64 {
    v.to_str_radix(10)
        .parse::<f64>()
        .expect("decimal integer text always parses as f64")
}

/// `div` for `Int`: flooring division (§6.4.2).
pub(crate) fn int_div_floor(a: i64, b: i64) -> Option<i64> {
    let q = a.checked_div(b)?;
    let r = a.checked_rem(b)?;
    Some(if r != 0 && ((r < 0) != (b < 0)) {
        q - 1
    } else {
        q
    })
}

/// `mod` for `Int`: remainder of flooring division.
pub(crate) fn int_mod_floor(a: i64, b: i64) -> Option<i64> {
    let r = a.checked_rem(b)?;
    Some(if r != 0 && ((r < 0) != (b < 0)) {
        r + b
    } else {
        r
    })
}

/// `div` for `Integer`: flooring division.
pub(crate) fn integer_div_floor(a: BigInt, b: BigInt) -> BigInt {
    let q = &a / &b;
    let r = &a % &b;
    if r != BigInt::from(0) && ((r < BigInt::from(0)) != (b < BigInt::from(0))) {
        q - 1
    } else {
        q
    }
}

/// `mod` for `Integer`: remainder of flooring division.
pub(crate) fn integer_mod_floor(a: BigInt, b: BigInt) -> BigInt {
    let r = &a % &b;
    if r != BigInt::from(0) && ((r < BigInt::from(0)) != (b < BigInt::from(0))) {
        r + b
    } else {
        r
    }
}

/// Binary (Stein) gcd over magnitudes, non-negative and exact at any width.
pub(crate) fn integer_gcd(a: &BigInt, b: &BigInt) -> BigInt {
    use num_bigint::BigUint;
    let mut m = a.magnitude().clone();
    let mut n = b.magnitude().clone();
    if m == BigUint::ZERO {
        return BigInt::from(n);
    }
    if n == BigUint::ZERO {
        return BigInt::from(m);
    }
    let shift = std::cmp::min(
        m.trailing_zeros().unwrap_or(0),
        n.trailing_zeros().unwrap_or(0),
    );
    n >>= n.trailing_zeros().unwrap_or(0);
    loop {
        m >>= m.trailing_zeros().unwrap_or(0);
        if n > m {
            std::mem::swap(&mut n, &mut m);
        }
        m -= &n;
        if m == BigUint::ZERO {
            break;
        }
    }
    BigInt::from(n << shift)
}

/// Normalise a ratio's fields (reduce by gcd, denominator positive).
pub(crate) fn ratio_normalized(num: BigInt, den: BigInt) -> Result<(BigInt, BigInt), &'static str> {
    if den.sign() == num_bigint::Sign::NoSign {
        return Err("Ratio has zero denominator");
    }
    let g = integer_gcd(&num, &den);
    let (mut n, mut d) = (num / &g, den / &g);
    if d.sign() == num_bigint::Sign::Minus {
        n = -n;
        d = -d;
    }
    Ok((n, d))
}

/// Build a `String` cons chain from host text.
pub(crate) fn alloc_text_chain<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    text: &str,
) -> Result<ArenaRef, Fault> {
    let mut elems: Vec<ArenaRef> = Vec::with_capacity(text.chars().count());
    for ch in text.chars() {
        let payload = vm
            .heap
            .arena
            .alloc(Value::IntHash(ch as u32 as i64))
            .map_err(|_| Fault::Exhausted {
                what: "value arena capacity",
            })?;
        let cell = match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
            Ok(r) => r,
            Err((_, v)) => {
                drop_children(vm, &v);
                for e in elems {
                    vm.heap.arena.drop_ref(e);
                }
                return Err(Fault::Exhausted {
                    what: "value arena capacity",
                });
            }
        };
        elems.push(cell);
    }
    let mut tail = match vm.heap.arena.alloc(Value::Nil) {
        Ok(r) => r,
        Err(_) => {
            for e in elems {
                vm.heap.arena.drop_ref(e);
            }
            return Err(Fault::Exhausted {
                what: "value arena capacity",
            });
        }
    };
    while let Some(head) = elems.pop() {
        match vm.heap.arena.alloc(Value::Cons(head, tail)) {
            Ok(c) => tail = c,
            Err((_, v)) => {
                drop_children(vm, &v);
                for e in elems {
                    vm.heap.arena.drop_ref(e);
                }
                return Err(Fault::Exhausted {
                    what: "value arena capacity",
                });
            }
        }
    }
    Ok(tail)
}

/// Read the host text of a `[Char]` chain, forcing every spine node and
/// character element through the STG machine (a lazy constructor application is
/// a thunk until demanded). Returns `None` when the chain is malformed.
pub(crate) fn text_of_forcing<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Option<String> {
    let mut out = String::new();
    let mut cur = r;
    let cap = vm.heap.arena.capacity().max(1);
    for _ in 0..cap {
        let node = crate::backend::stg::machine::force_for_materialize(prog, vm, cur).ok()?;
        match vm.heap.arena.get(node).cloned() {
            Some(Value::Nil) => return Some(out),
            Some(Value::Cons(h, t)) => {
                let ch = crate::backend::stg::machine::force_for_materialize(prog, vm, h).ok()?;
                match vm.heap.arena.get(ch).cloned() {
                    Some(Value::Sum(0, fields)) if !fields.is_empty() => {
                        match vm.heap.arena.get(fields[0]).cloned() {
                            Some(Value::IntHash(cp)) => out.push(
                                char::from_u32(cp as u32).unwrap_or(char::REPLACEMENT_CHARACTER),
                            ),
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
                cur = t;
            }
            _ => return None,
        }
    }
    None
}

/// Structural total order over acyclic arena values (derived Eq/Ord).
fn value_cmp<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    a: ArenaRef,
    b: ArenaRef,
) -> i8 {
    // Lists compare element-wise.
    if let (Some(xs), Some(ys)) = (list_refs(arena, a), list_refs(arena, b)) {
        return cmp_slices(arena, &xs, &ys);
    }
    match (arena.get(a), arena.get(b)) {
        (Some(va), Some(vb)) => value_cmp_ref(arena, va, vb),
        _ => 0,
    }
}

/// Element refs of a list value without forcing thunks.
fn list_refs<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<Vec<ArenaRef>> {
    if !matches!(arena.get(r), Some(Value::Cons(..)) | Some(Value::Nil)) {
        return None;
    }
    let cap = arena.capacity().max(1);
    let mut out = Vec::new();
    let mut cur = r;
    for _ in 0..cap {
        match arena.get(cur) {
            Some(Value::Nil) => return Some(out),
            Some(Value::Cons(h, t)) => {
                out.push(*h);
                if *t == cur {
                    return Some(out);
                }
                cur = *t;
            }
            _ => return Some(out),
        }
    }
    Some(out)
}

fn cmp_slices<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    xs: &[ArenaRef],
    ys: &[ArenaRef],
) -> i8 {
    for (i, x) in xs.iter().enumerate() {
        let Some(y) = ys.get(i) else {
            return 1;
        };
        let c = value_cmp(arena, *x, *y);
        if c != 0 {
            return c;
        }
    }
    xs.len().cmp(&ys.len()) as i8
}

fn value_cmp_ref<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    a: &Value<T>,
    b: &Value<T>,
) -> i8 {
    use Value::*;
    match (a, b) {
        (IntHash(x), IntHash(y)) => x.cmp(y) as i8,
        (DoubleHash(x), DoubleHash(y)) => x.total_cmp(y) as i8,
        (String(x), String(y)) => x.cmp(y) as i8,
        (Sum(i, px), Sum(j, py)) => {
            let c = i.cmp(j) as i8;
            if c != 0 {
                return c;
            }
            cmp_slices(arena, px, py)
        }
        (Set { elems: ex }, Set { elems: ey }) => cmp_slices(arena, ex, ey),
        (
            Array {
                bounds: bx,
                elems: ex,
            },
            Array {
                bounds: by,
                elems: ey,
            },
        ) => {
            let c = value_cmp(arena, *bx, *by);
            if c != 0 {
                return c;
            }
            cmp_slices(arena, ex, ey)
        }
        (Map { pairs: px }, Map { pairs: py }) => {
            for (i, (kx, vx)) in px.iter().enumerate() {
                let Some((ky, vy)) = py.get(i) else {
                    return 1;
                };
                let c = value_cmp(arena, *kx, *ky);
                if c != 0 {
                    return c;
                }
                let c = value_cmp(arena, *vx, *vy);
                if c != 0 {
                    return c;
                }
            }
            px.len().cmp(&py.len()) as i8
        }
        (Buffer(x), Buffer(y)) => {
            let mut out = 0i8;
            x.with_data(|xs| {
                y.with_data(|ys| {
                    for (xx, yy) in xs.iter().zip(ys.iter()) {
                        let c = match xx.partial_cmp(yy) {
                            Some(o) => o as i8,
                            None => 0,
                        };
                        if c != 0 {
                            out = c;
                            return;
                        }
                    }
                    out = xs.len().cmp(&ys.len()) as i8;
                });
            });
            out
        }
        _ => 0,
    }
}

/// Allocate an unlifted `Double#` leaf (a literal atom's value).
fn alloc_double_leaf<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: f64,
) -> Result<ArenaRef, Fault> {
    vm.heap
        .arena
        .alloc(Value::DoubleHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })
}

/// Allocate a lifted `Double` (`D# Double#`).
pub(crate) fn alloc_double<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: f64,
) -> Result<ArenaRef, Fault> {
    let payload = vm
        .heap
        .arena
        .alloc(Value::DoubleHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })?;
    match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Allocate a lifted `Char` (`C# Char#`).
fn alloc_char<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: u32,
) -> Result<ArenaRef, Fault> {
    let payload = vm
        .heap
        .arena
        .alloc(Value::IntHash(v as i64))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })?;
    match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// The `Int#` payload of a lifted `Int`.
pub(crate) fn un_int<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<i64> {
    match arena.get(r)? {
        Value::IntHash(i) => Some(*i),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::IntHash(i) => Some(*i),
            _ => None,
        },
        _ => None,
    }
}

/// The `Double#` payload of a lifted `Double`.
pub(crate) fn un_double<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<f64> {
    match arena.get(r)? {
        Value::DoubleHash(f) => Some(*f),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::DoubleHash(f) => Some(*f),
            _ => None,
        },
        _ => None,
    }
}

/// The `Char#` code point of a lifted `Char`.
fn un_char<T: Transcendental>(arena: &crate::arena::Arena<Value<T>>, r: ArenaRef) -> Option<u32> {
    match arena.get(r)? {
        Value::CharHash(c) => Some(*c),
        Value::IntHash(c) => u32::try_from(*c).ok(),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::CharHash(c) => Some(*c),
            Value::IntHash(c) => u32::try_from(*c).ok(),
            _ => None,
        },
        _ => None,
    }
}

/// Decode an `Integer` sum to its exact value.
fn un_integer<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<BigInt> {
    let Value::Sum(tag, payload) = arena.get(r)? else {
        return None;
    };
    let head = arena.get(*payload.first()?)?;
    match (*tag, head) {
        (0, Value::IntHash(i)) => Some(BigInt::from(*i)),
        (1, Value::Bytes(b)) => Some(BigInt::from_bytes_be(num_bigint::Sign::Plus, b)),
        (2, Value::Bytes(b)) => Some(BigInt::from_bytes_be(num_bigint::Sign::Minus, b)),
        _ => None,
    }
}

/// Allocate an `Integer` sum from an exact value.
pub(crate) fn alloc_integer<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: BigInt,
) -> Result<ArenaRef, Fault> {
    let (tag, payload) = match v.to_i64() {
        Some(i) => (0u32, Value::IntHash(i)),
        None if v.sign() == num_bigint::Sign::Minus => {
            let mut bytes = v.magnitude().to_bytes_be();
            while !bytes.len().is_multiple_of(8) {
                bytes.insert(0, 0);
            }
            (2u32, Value::Bytes(Box::new(bytes)))
        }
        None => {
            let mut bytes = v.magnitude().to_bytes_be();
            while !bytes.len().is_multiple_of(8) {
                bytes.insert(0, 0);
            }
            (1u32, Value::Bytes(Box::new(bytes)))
        }
    };
    let payload_ref = vm.heap.arena.alloc(payload).map_err(|_| Fault::Exhausted {
        what: "value arena capacity",
    })?;
    match vm.heap.arena.alloc(Value::Sum(tag, vec![payload_ref])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Allocate an atom literal as the EXISTING `#`-typed payload (`Int#`/`Double#`/
/// `Char#`/`ByteArray#`), never as a lifted constructor: lifting is the
/// constructor's job (`I#`/`D#`/`C#`).
pub(crate) fn alloc_literal<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    lit: &crate::ir::Lit,
) -> Result<ArenaRef, Fault> {
    match lit {
        crate::ir::Lit::Int(i) => alloc_int_leaf(vm, *i),
        crate::ir::Lit::Double(f) => alloc_double_leaf(vm, *f),
        crate::ir::Lit::Char(c) => {
            vm.heap
                .arena
                .alloc(Value::IntHash(*c as i64))
                .map_err(|_| Fault::Exhausted {
                    what: "value arena capacity",
                })
        }
        crate::ir::Lit::Bytes(b) => vm
            .heap
            .arena
            .alloc(Value::Bytes(Box::new(b.clone())))
            .map_err(|_| Fault::Exhausted {
                what: "value arena capacity",
            }),
    }
}

/// Run one registry builtin by its SYMBOL.
///
/// The numeric, comparison, conversion, show, integer and fault entries live
/// here as one symbol-dispatched implementation; `None`/unknown symbols fall
/// through to the fault arm (the caller checks `registry::meta` first).
/// Apply a first-class `Value::Builtin` block algorithm to one buffer operand
/// (or run it with `None` for a generator). Returns a fresh buffer value.
pub(crate) fn run_builtin_instance<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    instance: usize,
    input: Option<crate::arena::ArenaRef>,
) -> Result<crate::arena::ArenaRef, Fault> {
    let n = vm.heap.block_len;
    let input_handle = match input {
        None => None,
        Some(r) => match vm.heap.arena.get(r) {
            Some(Value::Buffer(h)) => Some(h.clone()),
            _ => {
                return Err(Fault::User {
                    message: "builtin operand is not a buffer value".into(),
                })
            }
        },
    };
    let out_handle = vm.heap.page_pool.take().ok_or(Fault::Exhausted {
        what: "buffer page pool exhausted",
    })?;
    let Some(inst) = vm.world.builtins.get_mut(instance).and_then(|s| s.as_mut()) else {
        return Err(Fault::User {
            message: "builtin instance has been released".into(),
        });
    };
    if let Some(input_handle) = input_handle.as_ref() {
        input_handle.with_data(|i| {
            out_handle.with_data_mut(|o| {
                let len = n.min(i.len()).min(o.len());
                let _ = inst.algo.process(Some(&i[..len]), &mut o[..len]);
            });
        });
    } else {
        out_handle.with_data_mut(|o| {
            let len = n.min(o.len());
            let _ = inst.algo.process(None, &mut o[..len]);
        });
    }
    match vm.heap.arena.alloc(Value::Buffer(out_handle)) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

pub(crate) fn run_symbol<T: Transcendental, const BUF: usize>(
    symbol: &str,
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> Option<PrimResult> {
    use num_bigint::BigInt;
    use num_traits::ToPrimitive;
    if let Some(tag) = symbol.strip_prefix("__ctor#") {
        let Ok(tag) = tag.parse::<u32>() else {
            return Some(PrimResult::Fault(Fault::User {
                message: format!("malformed constructor symbol `{symbol}`"),
            }));
        };
        return Some(run_sum_ctor(vm, tag, args));
    }
    Some(match symbol {
        ":" => alloc_cons_ctor(vm, args),
        "[]" => alloc_nil_ctor(vm),
        "__mk_unboxed_tuple2" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "__mk_unboxed_tuple2 needs two operands".into(),
                }));
            };
            let ac = match copy_owned(vm, a) {
                Ok(r) => r,
                Err(f) => return Some(PrimResult::Fault(f)),
            };
            let bc = match copy_owned(vm, b) {
                Ok(r) => r,
                Err(f) => {
                    vm.heap.arena.drop_ref(ac);
                    return Some(PrimResult::Fault(f));
                }
            };
            match vm.heap.arena.alloc(Value::UnboxedTuple2(ac, bc)) {
                Ok(r) => PrimResult::Value(r),
                Err((_, v)) => {
                    drop_children(vm, &v);
                    PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        "__unbox1_first" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "unboxed tuple projection needs one operand".into(),
                }));
            };
            let field = match vm.heap.arena.get(a) {
                Some(Value::UnboxedTuple1(x)) => *x,
                _ => {
                    return Some(PrimResult::Fault(Fault::User {
                        message: "projection needs an unboxed 1-tuple".into(),
                    }))
                }
            };
            match copy_owned(vm, field) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__unbox2_first_array"
        | "__unbox2_first_mutable_array"
        | "__unbox2_second_array"
        | "__unbox2_second_mutable_array" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "unboxed tuple projection needs one operand".into(),
                }));
            };
            let field = match vm.heap.arena.get(a) {
                Some(Value::UnboxedTuple2(x, y)) => {
                    if symbol.starts_with("__unbox2_first") {
                        *x
                    } else {
                        *y
                    }
                }
                other => {
                    return Some(PrimResult::Fault(Fault::User {
                        message: format!(
                            "projection `{symbol}` needs an unboxed 2-tuple, got {other:?}"
                        ),
                    }))
                }
            };
            match copy_owned(vm, field) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__unbox2_first" | "__unbox2_second" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "unboxed tuple projection needs one operand".into(),
                }));
            };
            let field = match vm.heap.arena.get(a) {
                Some(Value::UnboxedTuple2(x, y)) => {
                    if symbol == "__unbox2_first" {
                        *x
                    } else {
                        *y
                    }
                }
                other => {
                    return Some(PrimResult::Fault(Fault::User {
                        message: format!(
                            "projection `{symbol}` needs an unboxed 2-tuple, got {other:?}"
                        ),
                    }))
                }
            };
            match copy_owned(vm, field) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__array_hole" => PrimResult::Fault(Fault::ArrayHole),
        "__non_exhaustive" => PrimResult::Fault(Fault::NonExhaustive),
        "__cmp_eq" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "comparison needs two operands".into(),
                }));
            };
            let eq = value_cmp(&vm.heap.arena, a, b) == 0;
            match vm.heap.arena.alloc(Value::bool(eq)) {
                Ok(r) => PrimResult::Value(r),
                Err((_, v)) => {
                    drop_children(vm, &v);
                    PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        "stdout" => match vm
            .heap
            .arena
            .alloc(Value::Opaque(crate::program::STDOUT_HANDLE))
        {
            Ok(r) => PrimResult::Value(r),
            Err(_) => PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            }),
        },
        "stderr" => match vm
            .heap
            .arena
            .alloc(Value::Opaque(crate::program::STDERR_HANDLE))
        {
            Ok(r) => PrimResult::Value(r),
            Err(_) => PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            }),
        },
        "stdin" => match vm
            .heap
            .arena
            .alloc(Value::Opaque(crate::program::STDIN_HANDLE))
        {
            Ok(r) => PrimResult::Value(r),
            Err(_) => PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            }),
        },
        "__add_int" | "__sub_int" | "__mul_int" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Int operation needs two operands".into(),
                }));
            };
            let (x, y) = (un_int(&vm.heap.arena, a), un_int(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match symbol {
                        "__add_int" => x.wrapping_add(y),
                        "__sub_int" => x.wrapping_sub(y),
                        "__mul_int" => x.wrapping_mul(y),
                        _ => unreachable!(),
                    };
                    match alloc_int(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` arithmetic needs `Int` operands".into(),
                }),
            }
        }
        "__eq_int" | "__lt_int" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Int comparison needs two operands".into(),
                }));
            };
            let (x, y) = (un_int(&vm.heap.arena, a), un_int(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let b = match symbol {
                        "__eq_int" => x == y,
                        "__lt_int" => x < y,
                        _ => unreachable!(),
                    };
                    let v = Value::bool(b);
                    match vm.heap.arena.alloc(v) {
                        Ok(r) => PrimResult::Value(r),
                        Err((_, v)) => {
                            drop_children(vm, &v);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` comparison needs `Int` operands".into(),
                }),
            }
        }
        "__add_double" | "__sub_double" | "__mul_double" | "__div_double" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Double operation needs two operands".into(),
                }));
            };
            let (x, y) = (un_double(&vm.heap.arena, a), un_double(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match symbol {
                        "__add_double" => x + y,
                        "__sub_double" => x - y,
                        "__mul_double" => x * y,
                        "__div_double" => x / y,
                        _ => unreachable!(),
                    };
                    match alloc_double(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` arithmetic needs `Double` operands".into(),
                }),
            }
        }
        "__eq_double" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Double comparison needs two operands".into(),
                }));
            };
            let (x, y) = (un_double(&vm.heap.arena, a), un_double(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => match vm.heap.arena.alloc(Value::bool(x == y)) {
                    Ok(r) => PrimResult::Value(r),
                    Err((_, v)) => {
                        drop_children(vm, &v);
                        PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        })
                    }
                },
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` comparison needs `Double` operands".into(),
                }),
            }
        }
        "__show_double" | "__show_int" | "__show_integer" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "show needs an operand".into(),
                }));
            };
            let text = match symbol {
                "__show_double" => lifted_double(&vm.heap.arena, a).map(|f| format!("{f:?}")),
                "__show_int" => lifted_i64(&vm.heap.arena, a).map(|i| i.to_string()),
                "__show_integer" => lifted_big(&vm.heap.arena, a).map(|i| i.to_string()),
                _ => unreachable!(),
            };
            match text {
                Some(t) => match alloc_text_chain(vm, &t) {
                    Ok(r) => PrimResult::Value(r),
                    Err(f) => PrimResult::Fault(f),
                },
                None => PrimResult::Fault(Fault::User {
                    message: format!("show: operand is not a `{}`", symbol),
                }),
            }
        }
        "__integer_tag" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`integerTag` needs an Integer operand".into(),
                }));
            };
            let Some(big) = lifted_big(&vm.heap.arena, a) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`integerTag` needs an Integer operand".into(),
                }));
            };
            let tag = if big.to_i64().is_some() {
                0
            } else if big.sign() == num_bigint::Sign::Minus {
                2
            } else {
                1
            };
            match alloc_int(vm, tag) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__integer_magnitude_bytes" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`integerMagnitudeBytes` needs an Integer".into(),
                }));
            };
            let Some(big) = lifted_big(&vm.heap.arena, a) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`integerMagnitudeBytes` needs an Integer".into(),
                }));
            };
            let bytes = big.bits().div_ceil(64) * 8;
            match alloc_int(vm, bytes as i64) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__negate_int" | "__abs_int" | "__signum_int" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "unary Int operation needs an operand".into(),
                }));
            };
            let Some(i) = lifted_i64(&vm.heap.arena, a) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`Int` operation needs an `Int` operand".into(),
                }));
            };
            let v = match symbol {
                "__negate_int" => 0i64.wrapping_sub(i),
                "__abs_int" => i.wrapping_abs(),
                "__signum_int" => i.signum(),
                _ => unreachable!(),
            };
            match alloc_int(vm, v) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__negate_integer" | "__abs_integer" | "__signum_integer" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "unary Integer operation needs an operand".into(),
                }));
            };
            let Some(i) = lifted_big(&vm.heap.arena, a) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`Integer` operation needs an `Integer` operand".into(),
                }));
            };
            let v = match symbol {
                "__negate_integer" => -i,
                "__abs_integer" => i.magnitude().clone().into(),
                "__signum_integer" => BigInt::from(if i < BigInt::from(0) {
                    -1
                } else if i > BigInt::from(0) {
                    1
                } else {
                    0
                }),
                _ => unreachable!(),
            };
            match alloc_integer(vm, v) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__negate_double" | "__abs_double" | "__signum_double" | "__recip_double" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "unary Double operation needs an operand".into(),
                }));
            };
            let Some(f) = lifted_double(&vm.heap.arena, a) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`Double` operation needs a `Double` operand".into(),
                }));
            };
            let v = match symbol {
                "__negate_double" => -f,
                "__abs_double" => f.abs(),
                "__signum_double" => {
                    if f > 0.0 {
                        1.0
                    } else if f < 0.0 {
                        -1.0
                    } else {
                        f
                    }
                }
                "__recip_double" => 1.0 / f,
                _ => unreachable!(),
            };
            match alloc_double(vm, v) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__add_integer" | "__sub_integer" | "__mul_integer" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Integer operation needs two operands".into(),
                }));
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match symbol {
                        "__add_integer" => x + y,
                        "__sub_integer" => x - y,
                        "__mul_integer" => x * y,
                        _ => unreachable!(),
                    };
                    match alloc_integer(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Integer` arithmetic needs `Integer` operands".into(),
                }),
            }
        }
        "__lt_integer" | "__eq_integer" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Integer comparison needs two operands".into(),
                }));
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let c = if matches!(symbol, "__lt_integer") {
                        x < y
                    } else {
                        x == y
                    };
                    match vm.heap.arena.alloc(Value::bool(c)) {
                        Ok(r) => PrimResult::Value(r),
                        Err((_, v)) => {
                            drop_children(vm, &v);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Integer` comparison needs `Integer` operands".into(),
                }),
            }
        }
        "__lt_double" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Double comparison needs two operands".into(),
                }));
            };
            let (x, y) = (
                lifted_double(&vm.heap.arena, a),
                lifted_double(&vm.heap.arena, b),
            );
            match (x, y) {
                (Some(x), Some(y)) => match vm.heap.arena.alloc(Value::bool(x < y)) {
                    Ok(r) => PrimResult::Value(r),
                    Err((_, v)) => {
                        drop_children(vm, &v);
                        PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        })
                    }
                },
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` comparison needs `Double` operands".into(),
                }),
            }
        }
        "__lt_char" | "__eq_char" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Char comparison needs two operands".into(),
                }));
            };
            let (x, y) = (
                lifted_char(&vm.heap.arena, a),
                lifted_char(&vm.heap.arena, b),
            );
            match (x, y) {
                (Some(x), Some(y)) => {
                    let c = if matches!(symbol, "__lt_char") {
                        x < y
                    } else {
                        x == y
                    };
                    match vm.heap.arena.alloc(Value::bool(c)) {
                        Ok(r) => PrimResult::Value(r),
                        Err((_, v)) => {
                            drop_children(vm, &v);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Char` comparison needs `Char` operands".into(),
                }),
            }
        }
        "__quot_int" | "__rem_int" | "__div_int" | "__mod_int" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Int division needs two operands".into(),
                }));
            };
            let (x, y) = (lifted_i64(&vm.heap.arena, a), lifted_i64(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let r = match symbol {
                        "__quot_int" => x.checked_div(y),
                        "__rem_int" => x.checked_rem(y),
                        "__div_int" => int_div_floor(x, y),
                        "__mod_int" => int_mod_floor(x, y),
                        _ => unreachable!(),
                    };
                    match r {
                        Some(v) => match alloc_int(vm, v) {
                            Ok(r) => PrimResult::Value(r),
                            Err(f) => PrimResult::Fault(f),
                        },
                        None => PrimResult::Fault(Fault::User {
                            message: "`Int` division: divide by zero or overflow".into(),
                        }),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` division needs `Int` operands".into(),
                }),
            }
        }
        "__quot_integer" | "__rem_integer" | "__div_integer" | "__mod_integer" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "binary Integer division needs two operands".into(),
                }));
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    if y == BigInt::from(0) {
                        return Some(PrimResult::Fault(Fault::User {
                            message: "`Integer` division by zero".into(),
                        }));
                    }
                    let v = match symbol {
                        "__quot_integer" => x / y,
                        "__rem_integer" => x % y,
                        "__div_integer" => integer_div_floor(x, y),
                        "__mod_integer" => integer_mod_floor(x, y),
                        _ => unreachable!(),
                    };
                    match alloc_integer(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Integer` division needs `Integer` operands".into(),
                }),
            }
        }
        "__to_integer_int" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`toInteger` needs one operand".into(),
                }));
            };
            match lifted_i64(&vm.heap.arena, a) {
                Some(i) => match alloc_integer(vm, BigInt::from(i)) {
                    Ok(r) => PrimResult::Value(r),
                    Err(f) => PrimResult::Fault(f),
                },
                None => PrimResult::Fault(Fault::User {
                    message: "`__to_integer_int` needs an `Int` operand".into(),
                }),
            }
        }
        "__to_integer_integer" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`toInteger` needs one operand".into(),
                }));
            };
            match lifted_big(&vm.heap.arena, a) {
                Some(n) => match alloc_integer(vm, n) {
                    Ok(r) => PrimResult::Value(r),
                    Err(f) => PrimResult::Fault(f),
                },
                None => PrimResult::Fault(Fault::User {
                    message: "`__to_integer_integer` needs an `Integer` operand".into(),
                }),
            }
        }
        "__from_integer_int" | "__from_integer_integer" | "__from_integer_double" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromInteger` needs one operand".into(),
                }));
            };
            let Some(v) = lifted_big(&vm.heap.arena, a) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromInteger` needs a numeric operand".into(),
                }));
            };
            let out = match symbol {
                "__from_integer_int" => {
                    let truncated = crate::lower::literal_to_i64(&v);
                    alloc_int(vm, truncated)
                }
                "__from_integer_integer" => alloc_integer(vm, v),
                "__from_integer_double" => alloc_double(vm, integer_to_f64(&v)),
                _ => unreachable!(),
            };
            match out {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__from_rational_double" => {
            let Some(&a) = args.first() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs one operand".into(),
                }));
            };
            let Some(Value::Sum(_, fields)) = vm.heap.arena.get(a).cloned() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                }));
            };
            if fields.len() != 2 {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                }));
            }
            let Some(num) = lifted_big(&vm.heap.arena, fields[0]) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                }));
            };
            let Some(den) = lifted_big(&vm.heap.arena, fields[1]) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                }));
            };
            if den == BigInt::from(0) {
                return Some(PrimResult::Fault(Fault::User {
                    message: "Ratio has zero denominator".into(),
                }));
            }
            use num_traits::ToPrimitive;
            let Some(nf) = num.to_f64() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromRational` operand too large".into(),
                }));
            };
            let Some(df) = den.to_f64() else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`fromRational` operand too large".into(),
                }));
            };
            match alloc_double(vm, nf / df) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        "__gcd" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`gcd` needs two operands".into(),
                }));
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let g = integer_gcd(&x, &y);
                    match alloc_integer(vm, g) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`gcd` needs two `Integer` operands".into(),
                }),
            }
        }
        "__ratio_percent" => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`%` needs two operands".into(),
                }));
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            let (Some(x), Some(y)) = (x, y) else {
                return Some(PrimResult::Fault(Fault::User {
                    message: "`%` needs two `Integer` operands".into(),
                }));
            };
            match ratio_normalized(x, y) {
                Ok((n, d)) => {
                    let nr = match alloc_integer(vm, n) {
                        Ok(r) => r,
                        Err(f) => return Some(PrimResult::Fault(f)),
                    };
                    let dr = match alloc_integer(vm, d) {
                        Ok(r) => r,
                        Err(f) => {
                            vm.heap.arena.drop_ref(nr);
                            return Some(PrimResult::Fault(f));
                        }
                    };
                    match alloc_sum(vm, 0, vec![nr, dr]) {
                        Some(r) => PrimResult::Value(r),
                        None => {
                            vm.heap.arena.drop_ref(nr);
                            vm.heap.arena.drop_ref(dr);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                Err(msg) => PrimResult::Fault(Fault::User {
                    message: msg.to_string(),
                }),
            }
        }
        _ => return None,
    })
}

/// Run one primitive operation.
pub(crate) fn run<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    prim: &Prim,
    args: &[ArenaRef],
) -> PrimResult {
    let _ = prog;
    match prim {
        Prim::Cons => alloc_cons_ctor(vm, args),
        Prim::AddInt | Prim::SubInt | Prim::MulInt => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Int operation needs two operands".into(),
                });
            };
            let (x, y) = (un_int(&vm.heap.arena, a), un_int(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match prim {
                        Prim::AddInt => x.wrapping_add(y),
                        Prim::SubInt => x.wrapping_sub(y),
                        Prim::MulInt => x.wrapping_mul(y),
                        _ => unreachable!(),
                    };
                    match alloc_int(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` arithmetic needs `Int` operands".into(),
                }),
            }
        }
        Prim::EqInt | Prim::LtInt => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Int comparison needs two operands".into(),
                });
            };
            let (x, y) = (un_int(&vm.heap.arena, a), un_int(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let b = match prim {
                        Prim::EqInt => x == y,
                        Prim::LtInt => x < y,
                        _ => unreachable!(),
                    };
                    let v = Value::bool(b);
                    match vm.heap.arena.alloc(v) {
                        Ok(r) => PrimResult::Value(r),
                        Err((_, v)) => {
                            drop_children(vm, &v);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` comparison needs `Int` operands".into(),
                }),
            }
        }
        Prim::AddDouble | Prim::SubDouble | Prim::MulDouble | Prim::DivDouble => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Double operation needs two operands".into(),
                });
            };
            let (x, y) = (un_double(&vm.heap.arena, a), un_double(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match prim {
                        Prim::AddDouble => x + y,
                        Prim::SubDouble => x - y,
                        Prim::MulDouble => x * y,
                        Prim::DivDouble => x / y,
                        _ => unreachable!(),
                    };
                    match alloc_double(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` arithmetic needs `Double` operands".into(),
                }),
            }
        }
        Prim::EqDouble => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Double comparison needs two operands".into(),
                });
            };
            let (x, y) = (un_double(&vm.heap.arena, a), un_double(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => match vm.heap.arena.alloc(Value::bool(x == y)) {
                    Ok(r) => PrimResult::Value(r),
                    Err((_, v)) => {
                        drop_children(vm, &v);
                        PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        })
                    }
                },
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` comparison needs `Double` operands".into(),
                }),
            }
        }
        Prim::Fault | Prim::FaultPrim => {
            let msg = args
                .first()
                .and_then(|r| text_of_forcing(prog, vm, *r))
                .unwrap_or_else(|| "error".to_string());
            PrimResult::Fault(Fault::User { message: msg })
        }
        Prim::SetError => PrimResult::Fault(Fault::NonExhaustive),
        Prim::ArrayHoleFault => PrimResult::Fault(Fault::ArrayHole),
        Prim::Compare(_) => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "compare needs two operands".into(),
                });
            };
            let cmp = value_cmp(&vm.heap.arena, a, b);
            let b = match prim {
                Prim::Compare(crate::ir::CmpOp::Eq) => cmp == 0,
                Prim::Compare(crate::ir::CmpOp::Ne) => cmp != 0,
                Prim::Compare(crate::ir::CmpOp::Lt) => cmp < 0,
                Prim::Compare(crate::ir::CmpOp::Gt) => cmp > 0,
                Prim::Compare(crate::ir::CmpOp::Le) => cmp <= 0,
                Prim::Compare(crate::ir::CmpOp::Ge) => cmp >= 0,
                _ => unreachable!(),
            };
            match vm.heap.arena.alloc(Value::bool(b)) {
                Ok(r) => PrimResult::Value(r),
                Err((_, v)) => {
                    drop_children(vm, &v);
                    PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        Prim::ReadParam(idx) => {
            let name = prog.param_names.get(*idx).map(|s| s.as_str()).unwrap_or("");
            let v = match vm.world.param_value(name) {
                rill_core::traits::ParamValue::Float(f) => f as f64,
                rill_core::traits::ParamValue::Int(i) => i as f64,
                _ => 0.0,
            };
            match vm.heap.arena.alloc(Value::DoubleHash(v)) {
                Ok(r) => PrimResult::Value(r),
                Err(_) => PrimResult::Fault(Fault::Exhausted {
                    what: "value arena capacity",
                }),
            }
        }
        Prim::Opaque(id) => match vm.heap.arena.alloc(Value::Opaque(*id)) {
            Ok(r) => PrimResult::Value(r),
            Err(_) => PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            }),
        },
        Prim::ShowDouble | Prim::ShowInt | Prim::ShowInteger => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "show needs an operand".into(),
                });
            };
            let text = match prim {
                Prim::ShowDouble => lifted_double(&vm.heap.arena, a).map(|f| format!("{f:?}")),
                Prim::ShowInt => lifted_i64(&vm.heap.arena, a).map(|i| i.to_string()),
                Prim::ShowInteger => lifted_big(&vm.heap.arena, a).map(|i| i.to_string()),
                _ => unreachable!(),
            };
            match text {
                Some(t) => match alloc_text_chain(vm, &t) {
                    Ok(r) => PrimResult::Value(r),
                    Err(f) => PrimResult::Fault(f),
                },
                None => PrimResult::Fault(Fault::User {
                    message: format!("show: operand is not a {:?}", prim),
                }),
            }
        }
        Prim::IntegerTag => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "`integerTag` needs an Integer operand".into(),
                });
            };
            let Some(big) = lifted_big(&vm.heap.arena, a) else {
                return PrimResult::Fault(Fault::User {
                    message: "`integerTag` needs an Integer operand".into(),
                });
            };
            let tag = if big.to_i64().is_some() {
                0
            } else if big.sign() == num_bigint::Sign::Minus {
                2
            } else {
                1
            };
            match alloc_int(vm, tag) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        Prim::IntegerMagnitudeBytes => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "`integerMagnitudeBytes` needs an Integer".into(),
                });
            };
            let Some(big) = lifted_big(&vm.heap.arena, a) else {
                return PrimResult::Fault(Fault::User {
                    message: "`integerMagnitudeBytes` needs an Integer".into(),
                });
            };
            let bytes = big.bits().div_ceil(64) * 8;
            match alloc_int(vm, bytes as i64) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        Prim::NegateInt | Prim::AbsInt | Prim::SignumInt => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "unary Int operation needs an operand".into(),
                });
            };
            let Some(i) = lifted_i64(&vm.heap.arena, a) else {
                return PrimResult::Fault(Fault::User {
                    message: "`Int` operation needs an `Int` operand".into(),
                });
            };
            let v = match prim {
                Prim::NegateInt => 0i64.wrapping_sub(i),
                Prim::AbsInt => i.wrapping_abs(),
                Prim::SignumInt => i.signum(),
                _ => unreachable!(),
            };
            match alloc_int(vm, v) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        Prim::NegateInteger | Prim::AbsInteger | Prim::SignumInteger => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "unary Integer operation needs an operand".into(),
                });
            };
            let Some(i) = lifted_big(&vm.heap.arena, a) else {
                return PrimResult::Fault(Fault::User {
                    message: "`Integer` operation needs an `Integer` operand".into(),
                });
            };
            let v = match prim {
                Prim::NegateInteger => -i,
                Prim::AbsInteger => i.magnitude().clone().into(),
                Prim::SignumInteger => BigInt::from(if i < BigInt::from(0) {
                    -1
                } else if i > BigInt::from(0) {
                    1
                } else {
                    0
                }),
                _ => unreachable!(),
            };
            match alloc_integer(vm, v) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        Prim::NegateDouble | Prim::AbsDouble | Prim::SignumDouble | Prim::RecipDouble => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "unary Double operation needs an operand".into(),
                });
            };
            let Some(f) = lifted_double(&vm.heap.arena, a) else {
                return PrimResult::Fault(Fault::User {
                    message: "`Double` operation needs a `Double` operand".into(),
                });
            };
            let v = match prim {
                Prim::NegateDouble => -f,
                Prim::AbsDouble => f.abs(),
                Prim::SignumDouble => {
                    if f > 0.0 {
                        1.0
                    } else if f < 0.0 {
                        -1.0
                    } else {
                        f
                    }
                }
                Prim::RecipDouble => 1.0 / f,
                _ => unreachable!(),
            };
            match alloc_double(vm, v) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        Prim::AddInteger | Prim::SubInteger | Prim::MulInteger => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Integer operation needs two operands".into(),
                });
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match prim {
                        Prim::AddInteger => x + y,
                        Prim::SubInteger => x - y,
                        Prim::MulInteger => x * y,
                        _ => unreachable!(),
                    };
                    match alloc_integer(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Integer` arithmetic needs `Integer` operands".into(),
                }),
            }
        }
        Prim::LtInteger | Prim::EqInteger => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Integer comparison needs two operands".into(),
                });
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let c = if matches!(prim, Prim::LtInteger) {
                        x < y
                    } else {
                        x == y
                    };
                    match vm.heap.arena.alloc(Value::bool(c)) {
                        Ok(r) => PrimResult::Value(r),
                        Err((_, v)) => {
                            drop_children(vm, &v);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Integer` comparison needs `Integer` operands".into(),
                }),
            }
        }
        Prim::LtDouble => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Double comparison needs two operands".into(),
                });
            };
            let (x, y) = (
                lifted_double(&vm.heap.arena, a),
                lifted_double(&vm.heap.arena, b),
            );
            match (x, y) {
                (Some(x), Some(y)) => match vm.heap.arena.alloc(Value::bool(x < y)) {
                    Ok(r) => PrimResult::Value(r),
                    Err((_, v)) => {
                        drop_children(vm, &v);
                        PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        })
                    }
                },
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` comparison needs `Double` operands".into(),
                }),
            }
        }
        Prim::LtChar | Prim::EqChar => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Char comparison needs two operands".into(),
                });
            };
            let (x, y) = (
                lifted_char(&vm.heap.arena, a),
                lifted_char(&vm.heap.arena, b),
            );
            match (x, y) {
                (Some(x), Some(y)) => {
                    let c = if matches!(prim, Prim::LtChar) {
                        x < y
                    } else {
                        x == y
                    };
                    match vm.heap.arena.alloc(Value::bool(c)) {
                        Ok(r) => PrimResult::Value(r),
                        Err((_, v)) => {
                            drop_children(vm, &v);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Char` comparison needs `Char` operands".into(),
                }),
            }
        }
        Prim::QuotInt | Prim::RemInt | Prim::DivInt | Prim::ModInt => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Int division needs two operands".into(),
                });
            };
            let (x, y) = (lifted_i64(&vm.heap.arena, a), lifted_i64(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let r = match prim {
                        Prim::QuotInt => x.checked_div(y),
                        Prim::RemInt => x.checked_rem(y),
                        Prim::DivInt => int_div_floor(x, y),
                        Prim::ModInt => int_mod_floor(x, y),
                        _ => unreachable!(),
                    };
                    match r {
                        Some(v) => match alloc_int(vm, v) {
                            Ok(r) => PrimResult::Value(r),
                            Err(f) => PrimResult::Fault(f),
                        },
                        None => PrimResult::Fault(Fault::User {
                            message: "`Int` division: divide by zero or overflow".into(),
                        }),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` division needs `Int` operands".into(),
                }),
            }
        }
        Prim::QuotInteger | Prim::RemInteger | Prim::DivInteger | Prim::ModInteger => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Integer division needs two operands".into(),
                });
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    if y == BigInt::from(0) {
                        return PrimResult::Fault(Fault::User {
                            message: "`Integer` division by zero".into(),
                        });
                    }
                    let v = match prim {
                        Prim::QuotInteger => x / y,
                        Prim::RemInteger => x % y,
                        Prim::DivInteger => integer_div_floor(x, y),
                        Prim::ModInteger => integer_mod_floor(x, y),
                        _ => unreachable!(),
                    };
                    match alloc_integer(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Integer` division needs `Integer` operands".into(),
                }),
            }
        }
        Prim::ToIntegerInt => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "`toInteger` needs one operand".into(),
                });
            };
            match lifted_i64(&vm.heap.arena, a) {
                Some(i) => match alloc_integer(vm, BigInt::from(i)) {
                    Ok(r) => PrimResult::Value(r),
                    Err(f) => PrimResult::Fault(f),
                },
                None => PrimResult::Fault(Fault::User {
                    message: "`__to_integer_int` needs an `Int` operand".into(),
                }),
            }
        }
        Prim::ToIntegerInteger => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "`toInteger` needs one operand".into(),
                });
            };
            match lifted_big(&vm.heap.arena, a) {
                Some(n) => match alloc_integer(vm, n) {
                    Ok(r) => PrimResult::Value(r),
                    Err(f) => PrimResult::Fault(f),
                },
                None => PrimResult::Fault(Fault::User {
                    message: "`__to_integer_integer` needs an `Integer` operand".into(),
                }),
            }
        }
        Prim::FromIntegerInt | Prim::FromIntegerInteger | Prim::FromIntegerDouble => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromInteger` needs one operand".into(),
                });
            };
            let Some(v) = lifted_big(&vm.heap.arena, a) else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromInteger` needs a numeric operand".into(),
                });
            };
            let out = match prim {
                Prim::FromIntegerInt => {
                    let truncated = crate::lower::literal_to_i64(&v);
                    alloc_int(vm, truncated)
                }
                Prim::FromIntegerInteger => alloc_integer(vm, v),
                Prim::FromIntegerDouble => alloc_double(vm, integer_to_f64(&v)),
                _ => unreachable!(),
            };
            match out {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        Prim::FromRationalDouble => {
            let Some(&a) = args.first() else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs one operand".into(),
                });
            };
            let Some(Value::Sum(_, fields)) = vm.heap.arena.get(a).cloned() else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                });
            };
            if fields.len() != 2 {
                return PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                });
            }
            let Some(num) = lifted_big(&vm.heap.arena, fields[0]) else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                });
            };
            let Some(den) = lifted_big(&vm.heap.arena, fields[1]) else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromRational` needs a Ratio operand".into(),
                });
            };
            if den == BigInt::from(0) {
                return PrimResult::Fault(Fault::User {
                    message: "Ratio has zero denominator".into(),
                });
            }
            use num_traits::ToPrimitive;
            let Some(nf) = num.to_f64() else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromRational` operand too large".into(),
                });
            };
            let Some(df) = den.to_f64() else {
                return PrimResult::Fault(Fault::User {
                    message: "`fromRational` operand too large".into(),
                });
            };
            match alloc_double(vm, nf / df) {
                Ok(r) => PrimResult::Value(r),
                Err(f) => PrimResult::Fault(f),
            }
        }
        Prim::Gcd => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "`gcd` needs two operands".into(),
                });
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let g = integer_gcd(&x, &y);
                    match alloc_integer(vm, g) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`gcd` needs two `Integer` operands".into(),
                }),
            }
        }
        Prim::RatioPercent => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "`%` needs two operands".into(),
                });
            };
            let (x, y) = (lifted_big(&vm.heap.arena, a), lifted_big(&vm.heap.arena, b));
            let (Some(x), Some(y)) = (x, y) else {
                return PrimResult::Fault(Fault::User {
                    message: "`%` needs two `Integer` operands".into(),
                });
            };
            match ratio_normalized(x, y) {
                Ok((n, d)) => {
                    let nr = match alloc_integer(vm, n) {
                        Ok(r) => r,
                        Err(f) => return PrimResult::Fault(f),
                    };
                    let dr = match alloc_integer(vm, d) {
                        Ok(r) => r,
                        Err(f) => {
                            vm.heap.arena.drop_ref(nr);
                            return PrimResult::Fault(f);
                        }
                    };
                    match alloc_sum(vm, 0, vec![nr, dr]) {
                        Some(r) => PrimResult::Value(r),
                        None => {
                            vm.heap.arena.drop_ref(nr);
                            vm.heap.arena.drop_ref(dr);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                Err(msg) => PrimResult::Fault(Fault::User {
                    message: msg.to_string(),
                }),
            }
        }
        other => PrimResult::Fault(Fault::User {
            message: format!("primitive {:?} is not implemented yet", other),
        }),
    }
}

/// Call a host FFI function/constructor entry.
pub(crate) fn run_host<T: Transcendental, const BUF: usize>(
    _prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    symbol: &str,
    _args: &[ArenaRef],
) -> PrimResult {
    let _ = vm;
    PrimResult::Fault(Fault::User {
        message: format!("host FFI entry `{symbol}` is not available in this backend yet"),
    })
}
