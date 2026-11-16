//! FFI signature descriptors: the language-side contract for foreign builtins.
//!
//! A `foreign name : TypeExpr;` declaration is converted into an [`FfiSig`] — a
//! flat list of PARAMETER TYPES consumed by inference and lowering. There is no
//! separate parameter enum: a parameter is a [`ValueTy`], and its ROLE at the
//! boundary is read off that type by [`FfiSig::role_of`]. One representation of
//! "a parameter" therefore serves both the type checker and the FFI layer.

use crate::ast::TypeExpr;
use crate::types::ty::{TypeEnv, ValueTy};

/// The ROLE a foreign parameter's type plays at the FFI boundary.
///
/// This is a VIEW of [`ValueTy`], not a second type: each variant is exactly
/// one shape a parameter type can have, and [`FfiSig::role_of`] is the only
/// place the mapping is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiSlot {
    /// `FixedBuffer elem` — a buffer argument. It may be omitted at a call site
    /// (a combinator feeds it, or the call is a partial application).
    Buffer,
    /// A compile-time constant the factory folds into its builtin's params: a
    /// registered FFI scalar (`Double`/`Int`/`String`, and whatever else the
    /// registry marks).
    Scalar,
    /// A record config, lowered by flattening its schema fields.
    Record,
}

/// Whether `elem` may be the SAMPLE ELEMENT of a buffer on the FFI boundary.
///
/// The rule belongs HERE, not in the type registry: it is a statement about what
/// the host can materialise (the page is `[f32]`, and the lifted value is a
/// `.Double(…)` boxing of the same word), so it is a property of the BOUNDARY
/// rather than of the type. `Double` is the only element today — it is the only
/// one a program can name or observe.
pub(crate) fn is_ffi_buffer_element(
    env: &crate::types::ty::TypeEnv,
    elem: &crate::types::ty::ValueTy,
) -> bool {
    // By TYPE, not by a registry row: `Double` is `data Double = D# Double#`, so
    // it is absent from the scalar table — and every buffer signature
    // (`foreign sine : … -> FixedBuffer Double`) names it. The leaf spelling is
    // the same lifted type written the compiler's other way, so both answer.
    use crate::types::ty::ValueTy;
    match elem {
        ValueTy::Double => true,
        ValueTy::Con(n, args) => args.is_empty() && n.is(env, "Double"),
        _ => false,
    }
}

/// Validate a foreign call's RESULT type.
///
/// A result is ONE value, so this does not count channels — but the element it
/// carries must still be one the host can produce: `FixedBuffer Int` is not a
/// type the FFI layer can return, while `FixedBuffer Double` is. The check is
/// the same one a PARAMETER gets, so a result cannot be more permissive than an
/// argument.
fn validate_result_typeexpr(
    env: &TypeEnv,
    te: &TypeExpr,
    _module: crate::types::ty::ModuleId,
) -> Option<()> {
    let expanded = env.expand_alias_expr(te);
    // A result must be a buffer the host can produce, which is exactly: a
    // `FixedBuffer elem` whose element the registry marks.
    let elem = env
        .vty_of_expr(&expanded)?
        .buffer_element_ty(env)
        .cloned()?;
    if !is_ffi_buffer_element(env, &elem) {
        return None;
    }
    Some(())
}

/// A parsed foreign function signature.
#[derive(Debug, Clone, PartialEq)]
pub struct FfiSig {
    /// Parameter TYPES in declaration order. The role each plays at the boundary
    /// is [`Self::role_of`]'s answer, not a field here.
    pub params: Vec<ValueTy>,
    /// The RESULT type. A foreign signature is an ordinary arrow, so partial
    /// application must be able to rebuild the remaining arrow from its own
    /// parameters ending in this — without the result there is nothing to
    /// rebuild and a partial call cannot be typed at all.
    pub ret: ValueTy,
    /// Display names of the scalar params in declaration order (host tooling
    /// addresses a built-in's scalar params by these names). Filled from the
    /// catalog-backed name table ([`foreign_param_names`]); a name absent from
    /// the table falls back to index names (`param0`, `param1`, …).
    pub param_names: Vec<String>,
    /// The module that declared this signature.
    ///
    /// A signature is a declaration like any other, so the names in its
    /// parameter types resolve from where it was WRITTEN — not from the caller.
    /// Keeping the module here is what lets [`Self::role_of`] answer without a
    /// caller-supplied scope: a `Tape` parameter declared in the FFI catalog is
    /// the catalog's `Tape`, whoever asks.
    pub module: crate::types::ty::ModuleId,
}

impl FfiSig {
    /// The boundary ROLE of the parameter at `index`.
    pub fn role_of(&self, env: &TypeEnv, index: usize) -> Option<FfiSlot> {
        role_of_vty(env, self.params.get(index)?, self.module)
    }

    /// The role of every parameter, in declaration order.
    pub fn roles(&self, env: &TypeEnv) -> Vec<Option<FfiSlot>> {
        (0..self.params.len())
            .map(|i| self.role_of(env, i))
            .collect()
    }
}

/// THE mapping from a parameter's [`ValueTy`] to its boundary role.
///
/// This is the only place a value type becomes an [`FfiSlot`]. Every legal
/// parameter shape maps to exactly one role:
///
/// * `Buffer(_)` → [`FfiSlot::Buffer`] — a `FixedBuffer elem` argument;
/// * a leaf scalar (`Int`/`Double`/`String` — the shapes a registry-marked FFI
///   scalar denotes) → [`FfiSlot::Scalar`], folded into the builtin's params;
/// * a constructor-only declared type (`Con(name, [])` where the name is data)
///   → [`FfiSlot::Record`], flattened field by field. `Bool` and the config
///   records are this shape;
/// * anything else — a unit, a function type, or a constructor APPLIED to
///   arguments such as a `Tape` handle — has no role, because nothing at a call
///   site produces one.
pub fn role_of_vty(
    env: &TypeEnv,
    ty: &ValueTy,
    from: crate::types::ty::ModuleId,
) -> Option<FfiSlot> {
    if ty.is_buffer(env) {
        return Some(FfiSlot::Buffer);
    }
    match ty {
        ValueTy::Int | ValueTy::Double | ValueTy::String => Some(FfiSlot::Scalar),
        // `Int` and `Double` are DECLARED `data` (`data Int = I# Int#`), so a
        // signature's `Double` arrives as `Con("Double", [])` and the `Record`
        // arm below would claim it — measured: `sine 440.0 0.5 0.0` reported
        // "argument of `sine` must be a record literal", because its `Double`
        // parameters were classified as RECORDS.
        //
        // A numeric `data` type is a host SCALAR: its constructor carries one
        // unlifted word, which is exactly what crosses the FFI boundary.
        ValueTy::Con(name, args) if args.is_empty() && name.is(env, "Int") => Some(FfiSlot::Scalar),
        ValueTy::Con(name, args) if args.is_empty() && name.is(env, "Double") => {
            Some(FfiSlot::Scalar)
        }
        ValueTy::Con(name, args)
            if args.is_empty() && env.is_declared_data(&name.as_str(&env), from) =>
        {
            Some(FfiSlot::Record)
        }
        _ => None,
    }
}

/// A record schema (field name, scalar type, default), mirroring the legacy
/// `RecordSchema`. Filled from a `data` declaration's fields; the catalog's
/// `data` syntax carries no defaults, so `default` is sourced from
/// [`foreign_record_defaults`] (the legacy `RecordField::default` values).
#[derive(Debug, Clone, PartialEq)]
pub struct FfiRecordSchema {
    /// Fields in declaration order. A list-of-record field (`bands: List
    /// EqBand`) is represented as [`FfiScalar::BandList`] carrying the band
    /// record type name — it flattens to one band-record's fields per element.
    pub fields: Vec<(String, FfiScalar, Option<f64>)>,
}

/// The scalar element type of a record field.
#[derive(Debug, Clone, PartialEq)]
pub enum FfiScalar {
    /// A `Double`-typed field.
    Double,
    /// An `Int`-typed field.
    Int,
    /// A `List`-typed field of band records (`bands: List EqBand`): a sequence
    /// of band records, each flattened in schema order. Holds the band record
    /// type name.
    BandList(String),
}

/// The legacy `RecordField::default` values for the migrated record configs
/// (`dry_wet`/`mixer`/`eq`), verified against `rill-lang/src/register.rs`'s
/// `RecordSchema::new` calls. The catalog `data` syntax carries no defaults, so
/// the FFI schema sources them from here — an omitted field keeps its legacy
/// default instead of silently becoming 0.0.
pub(crate) fn foreign_record_defaults(type_name: &str, field_name: &str) -> Option<f64> {
    const TABLE: &[(&str, &[(&str, f64)])] = &[
        ("DryWetConfig", &[("mix", 0.5)]),
        ("MixerConfig", &[("buses", 0.0), ("master_vol", 1.0)]),
        (
            "EqBand",
            &[
                ("freq", 1000.0),
                ("q", 1.0),
                ("gain_db", 0.0),
                ("band_type", 0.0),
            ],
        ),
    ];
    TABLE
        .iter()
        .find(|(t, _)| *t == type_name)
        .and_then(|(_, fields)| fields.iter().find(|(f, _)| *f == field_name))
        .map(|(_, v)| *v)
}

/// The catalog-backed scalar-param display names, mirroring the legacy
/// `BuiltinSig::param_names` registrations (verified against each crate's
/// `with_names` calls).
///
/// A name missing from this table falls back to index names in
/// [`ffi_sig_from_typeexpr`].
pub fn foreign_param_names(name: &str) -> Vec<String> {
    const TABLE: &[(&str, &[&str])] = &[
        ("sine", &["freq", "amp", "phase"]),
        ("saw", &["freq", "amp", "phase"]),
        ("square", &["freq", "amp", "phase"]),
        ("triangle", &["freq", "amp", "phase"]),
        ("noise", &["amp"]),
        ("noise_pink", &["amp"]),
        ("noise_brown", &["amp"]),
        ("complex", &["re", "im"]),
        ("ay38910", &["clock", "regs"]),
        ("sampler", &["gate", "rate", "amp", "cubic", "source"]),
        ("leaky_integrator", &["coeff"]),
        ("onepole", &["cutoff"]),
        ("moog", &["cutoff", "resonance"]),
        ("lowpass", &["cutoff", "q"]),
        ("highpass", &["cutoff", "q"]),
        ("biquad", &["cutoff", "q", "gain_db"]),
        ("bandpass", &["cutoff", "q", "gain_db"]),
        ("notch", &["cutoff", "q", "gain_db"]),
        ("peak", &["cutoff", "q", "gain_db"]),
        ("lowshelf", &["cutoff", "q", "gain_db"]),
        ("highshelf", &["cutoff", "q", "gain_db"]),
        ("delay", &["time", "feedback", "mix"]),
        ("distortion", &["drive", "gain"]),
        ("limiter", &["threshold", "release"]),
        ("graphic_eq", &["gain"]),
        ("spectralgate", &["threshold", "ratio"]),
        ("spectraldelay", &["mix", "feedback"]),
        ("convolver", &["ir_gain", "mix"]),
        ("analog_moog", &["cutoff", "resonance"]),
        (
            "lofi",
            &[
                "bit_depth",
                "sample_rate",
                "dry_wet",
                "gain",
                "bitcrush",
                "sr_reduction",
                "noise",
            ],
        ),
        ("read_head", &["delay"]),
    ];
    TABLE
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, names)| names.iter().map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

/// Read a record type's scalar fields through [`TypeEnv::data_of`], converting
/// `ValueTy::Double` → [`FfiScalar::Double`] and `ValueTy::Int` →
/// [`FfiScalar::Int`]. A `List`-typed field of band records (`bands: List
/// EqBand`) becomes [`FfiScalar::BandList`] carrying the band record type
/// name. Defaults come from [`foreign_record_defaults`] (the legacy
/// `RecordField::default` values). Returns `None` when the type is not a
/// declared record.
pub fn ffi_record_schema(
    env: &TypeEnv,
    type_name: &str,
    module: crate::types::ty::ModuleId,
) -> Option<FfiRecordSchema> {
    // A record is the single-constructor case of the ONE data shape; a sum type
    // has no selectors, so it has no record schema.
    let ctor = env.data_of(type_name, module)?.sole_constructor()?;
    let mut out = Vec::new();
    for field in &ctor.fields {
        let name = field.name.as_ref()?;
        let vty = &field.ty;
        let default = foreign_record_defaults(type_name, name.as_str());
        match vty {
            // BY NAME, not by the leaf variant: `Int` and `Double` are declared
            // `data Int = I# Int#` / `data Double = D# Double#`, so a record
            // field's type arrives as `Con("Double", [])` and the leaf arms
            // below never matched. Measured: `data MyBand = MyBand { freq:
            // Double }` produced an EMPTY field list, so every band record
            // flattened to nothing and `eq_parametric` received no config.
            _ if env.is_double_ty(vty) => {
                out.push((name.clone(), FfiScalar::Double, default));
            }
            _ if env.is_int_ty(vty) => {
                out.push((name.clone(), FfiScalar::Int, default));
            }
            // The leaf spellings are the SAME lifted types written the
            // compiler's other way, so they answer through the same queries
            // above and need no arms of their own.
            ValueTy::String => {
                // A `String` field has no host scalar form: it is a byte array,
                // not a number in the flat parameter list.
            }
            // `Integer` has no host scalar representation: a bignum record
            // field cannot cross the FFI boundary as an f32/i64 parameter.
            // `Integer` is a declared sum now: no host scalar denotes a bignum.
            _ if env.is_integer_ty(vty) => {}
            // `bands: List EqBand` — a sequence of band records, each flattened
            // in the band schema's field order at lowering.
            ValueTy::Con(head, args)
                if head.is(&env, crate::types::ty::LIST_TY)
                    && args.len() == 1
                    && matches!(&args[0], ValueTy::Con(_band_ty, _)) =>
            {
                let ValueTy::Con(band_ty, _) = &args[0] else {
                    unreachable!()
                };
                out.push((
                    name.clone(),
                    FfiScalar::BandList(band_ty.as_str(&env)),
                    default,
                ));
            }
            _ => {} // other non-scalar fields contribute no params.
        }
    }
    Some(FfiRecordSchema { fields: out })
}

/// Convert a carried `TypeExpr` (`a -> b -> c -> r`) into an [`FfiSig`].
///
/// A parameter is stored as the [`ValueTy`] its written type DENOTES, so the
/// signature carries one representation and [`FfiSig::role_of`] reads the
/// boundary role off it. A parameter type that denotes nothing, or a buffer
/// whose element the host cannot produce, makes the whole signature `None`:
///
/// * a buffer parameter's element is resolved through the registry and CHECKED
///   ([`TypeEnv::is_buffer_element_ty`]) — `FixedBuffer Double` converts,
///   `FixedBuffer Int` does not;
/// * a non-buffer parameter must denote a value type ([`TypeEnv::vty_of_expr`]),
///   which is what tells a registered scalar (`Double`/`Int`/`String`) from a
///   declared record (`Bool`, a config type).
///
/// The result type must be one `FixedBuffer` channel with a legal element.
/// Returns `None` for a malformed signature (non-carried, unsupported result,
/// or a wrong element).
pub fn ffi_sig_from_typeexpr(
    env: &TypeEnv,
    name: &str,
    te: &TypeExpr,
    module: crate::types::ty::ModuleId,
) -> Option<FfiSig> {
    // Unroll the carried arrows into a flat param list.
    let mut params = Vec::new();
    let mut ret = te;
    loop {
        match ret {
            TypeExpr::TFunc(args, r) => {
                // The parser's carried arrows are flat (`a -> b -> c -> r` →
                // `TFunc([a,b,c], r)`); a nested one-arg TFunc also unrolls here.
                for a in args {
                    params.push(param_vty(env, a, module)?);
                }
                ret = r;
            }
            _other => {
                validate_result_typeexpr(env, _other, module)?;
                return Some(FfiSig {
                    module,
                    param_names: param_names_for(name, &params),
                    ret: {
                        // The carried arrows are done; `ret` now names the
                        // result. An unrollable shape (a bare non-arrow
                        // signature) falls through to the entry type below.
                        let mut r = ret;
                        while let TypeExpr::TFunc(_, inner) = r {
                            r = inner;
                        }
                        match env.vty_of_expr(r) {
                            Some(t) => t,
                            None => return None,
                        }
                    },
                    params,
                });
            }
        }
    }
}

/// Scalar display names in declaration order: the catalog table for known
/// builtins, index names (`param0`, `param1`, …) for unknown/foreign ones.
fn param_names_for(name: &str, params: &[ValueTy]) -> Vec<String> {
    let table = foreign_param_names(name);
    let mut next = 0usize;
    let mut scalar_idx = 0usize;
    let mut out = Vec::new();
    for p in params {
        if matches!(p, ValueTy::Int | ValueTy::Double | ValueTy::String) {
            out.push(
                table
                    .get(next)
                    .cloned()
                    .unwrap_or_else(|| format!("param{scalar_idx}")),
            );
            next += 1;
            scalar_idx += 1;
        }
    }
    out
}

/// The [`ValueTy`] one written parameter type denotes, checked for the FFI
/// boundary.
///
/// A parameter must denote a type the boundary can actually carry, so the
/// signature conversion rejects a parameter whose type has no role
/// ([`role_of_vty`]) — a declaration a program could never satisfy is refused
/// where it is written, not at every call site. A BUFFER parameter
/// (`FixedBuffer elem`) separately keeps its element checked, so a wrong
/// element is rejected by the same walk.
fn param_vty(env: &TypeEnv, te: &TypeExpr, module: crate::types::ty::ModuleId) -> Option<ValueTy> {
    // A synonym is TRANSPARENT: `type B = FixedBuffer Double` names a buffer
    // exactly as the target does.
    let expanded = env.expand_alias_expr(te);
    // ONE conversion: the written type denotes a value type, and the boundary
    // rules are asked of that value type. A buffer's element is checked here
    // because the host can only materialise the registry's element; a `Tape`
    // parameter denotes `Con("Tape", [elem])` and is rejected by having no
    // role, not by a special case.
    let vty = env.vty_of_expr(&expanded)?;
    if let Some(elem) = vty.buffer_element_ty(env) {
        if !is_ffi_buffer_element(env, elem) {
            return None;
        }
    }
    role_of_vty(env, &vty, module)?;
    Some(vty)
}
