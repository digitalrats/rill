//! SP-3a: FFI layer — foreign fn declarations + FixedBuffer/Buffer types.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::types::ty::{ModuleId, TypeEnv, ValueTy};
use common::*;

/// The module a hand-built foreign signature is declared in: the FFI catalog.
fn catalog(env: &TypeEnv) -> ModuleId {
    env.module_named("Rill").expect("the FFI catalog exists")
}

#[test]
fn signal_prelude_registers_fixedbuffer_and_buffer() {
    // `FixedBuffer elem` is a builtin signal-channel ctor (kind `* -> *`), and
    // `Buffer` a builtin class over buffer types. The prelude's instance
    // head is MONOMORPHIC in the element (`FixedBuffer Double`), so it registers
    // under the full applied type — the element is part of the instance, and
    // there is no element-free `FixedBuffer` key.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    assert_eq!(env.type_ctor_arity("FixedBuffer"), Some(1));
    assert!(env.is_buffer_ctor("FixedBuffer"));
    assert!(env.class_of("Buffer", catalog(&env)).is_some());
    let from = catalog(&env);
    // The prelude declares `instance Buffer (FixedBuffer a)` — §4.3.2 requires a
    // VARIABLE argument, so the element cannot be named in the head (GHC
    // 9.10.3 with -XHaskell2010 rejects `instance Buffer (FixedBuffer Double)`).
    // The element is enforced where it is used; the instance's key is the
    // constructor's own name.
    assert!(env.instance_of("Buffer", "FixedBuffer", from).is_some());
    assert!(env
        .instance_of("Buffer", "FixedBuffer Double", from)
        .is_none());
}

#[test]
fn buffer_typeclass_registers_from_signal_prelude() {
    // `Buffer` is a builtin class over buffer types, `FixedBuffer a` the
    // signal-channel type. `main` is trivial — this proves the SIGNAL_PRELUDE
    // parses, registers, and the instance kind-checks.
    let src = r#"
        class UsesBuffer a where { use_buf :: FixedBuffer a -> FixedBuffer a; }
        main = 1.0;
    "#;
    // Compile + single run must succeed: the SIGNAL_PRELUDE parses, registers,
    // and the instance kind-checks, and `main = 1.0` runs to a Double(1.0).
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).unwrap();
    assert_eq!(
        un_double(&prog, prog.arena().get(prog.result().unwrap()).unwrap()),
        Some(1.0)
    );
}

#[test]
fn foreign_fn_in_brace_where_block_parses() {
    // Regression: `parse_foreign_def` must leave the trailing `;` for
    // `parse_where_block` (brace style) to consume — double-eating used to
    // fail with "expected Semi, found Ident(x)".
    let src = r"
        module Test where
        import Rill;
        main = x where { foreign biquad : FixedBuffer Double -> FixedBuffer Double; x = 1.0; }
    ";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let main = prog.decl_named("main").expect("main def");
    assert!(main.where_decls().iter().any(|d| matches!(
        d,
        crate::ast::Decl::Foreign { name, .. } if name == "biquad"
    )));
}

#[test]
fn foreign_fn_declaration_parses() {
    // `foreign fn name : TypeExpr;` — a carried signal signature. Parsing alone
    // is the bar here; resolution lands in Task 4.
    let src = r"
        foreign biquad : Double -> Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
        main = 1.0;
    ";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let foreign = prog
        .decls
        .iter()
        .find_map(|d| match d {
            crate::ast::Decl::Foreign { name, sig, .. } if name == "biquad" => Some(sig),
            _ => None,
        })
        .expect(r"foreign biquad not found");
    // Pin the flat-curried signature shape: `Double -> Double -> Double -> Double
    // -> FixedBuffer Double -> FixedBuffer Double` (buffer-LAST: signal trails).
    assert_eq!(
        foreign,
        &crate::ast::TypeExpr::TFunc(
            vec![
                crate::ast::TypeExpr::TName("Double".into()),
                crate::ast::TypeExpr::TName("Double".into()),
                crate::ast::TypeExpr::TName("Double".into()),
                crate::ast::TypeExpr::TName("Double".into()),
                crate::ast::TypeExpr::TApp(
                    "FixedBuffer".into(),
                    vec![crate::ast::TypeExpr::TName("Double".into())]
                ),
            ],
            Box::new(crate::ast::TypeExpr::TApp(
                "FixedBuffer".into(),
                vec![crate::ast::TypeExpr::TName("Double".into())]
            ))
        )
    );
}

#[test]
fn foreign_declaration_defaults_the_external_name_to_the_local_name() {
    let src = "foreign gain : Double -> FixedBuffer Double -> FixedBuffer Double; main = 1.0;";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let body = prog
        .decls
        .iter()
        .find_map(|d| match d {
            crate::ast::Decl::Foreign { name, body, .. } if name == "gain" => Some(body.clone()),
            _ => None,
        })
        .expect("foreign gain not found");
    assert_eq!(
        body,
        crate::ast::ForeignBody::Host {
            symbol: "gain".to_string()
        },
        "an omitted external name defaults to the declaration's local name"
    );
}

#[test]
fn foreign_declaration_takes_an_explicit_external_name() {
    let src = "foreign \"gain_impl\" gain : Double -> FixedBuffer Double -> FixedBuffer Double; main = 1.0;";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let body = prog
        .decls
        .iter()
        .find_map(|d| match d {
            crate::ast::Decl::Foreign { name, body, .. } if name == "gain" => Some(body.clone()),
            _ => None,
        })
        .expect("foreign gain not found");
    assert_eq!(
        body,
        crate::ast::ForeignBody::Host {
            symbol: "gain_impl".to_string()
        },
        "the string annotation names the Rust factory, not the language name"
    );
}

#[test]
fn foreign_with_external_name_resolves_the_registry_by_that_name() {
    use crate::ffi::ForeignRegistry;
    use rill_core::traits::Algorithm;
    use rill_core::traits::ParameterWrite;

    struct Gain(f64);
    impl<T: rill_core::math::Transcendental> Algorithm<T> for Gain {
        fn process(
            &mut self,
            input: Option<&[T]>,
            output: &mut [T],
        ) -> rill_core::ProcessResult<()> {
            let x = input.unwrap_or(&[]);
            for (o, &i) in output.iter_mut().zip(x.iter()) {
                *o = i * T::from_f64(self.0);
            }
            Ok(())
        }
        fn reset(&mut self) {}
    }
    impl ParameterWrite for Gain {
        fn write_parameter(
            &mut self,
            name: &str,
            value: rill_core::traits::ParamValue,
        ) -> rill_core::ProcessResult<()> {
            match name {
                "gain" => {
                    self.0 = value.as_f32().map(f64::from).unwrap_or(1.0);
                    Ok(())
                }
                _ => Err(rill_core::ProcessError::parameter(format!(
                    "`{name}` is not a parameter of `gain`"
                ))),
            }
        }
    }

    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_block("gain_impl", |params: &[f64], _sr: f32, _alloc| {
        Box::new(Gain(params.first().copied().unwrap_or(1.0)))
    });
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"
        module Test where
        import Rill;
        foreign "gain_impl" gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = gain 0.5 (square 0.0 1.0 0.0);
    "#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert_eq!(out, [0.5, 0.5, 0.5, 0.5]);
}

#[test]
fn foreign_sig_describes_signal_and_scalar_params() {
    use crate::ast::TypeExpr;
    use crate::types::ffi::{ffi_sig_from_typeexpr, FfiSlot};

    // `Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double` — the
    // signal channel trails the scalar params (buffer-LAST).
    let te = TypeExpr::TFunc(
        vec![
            TypeExpr::TName("Double".into()),
            TypeExpr::TName("Double".into()),
            TypeExpr::TName("Double".into()),
            TypeExpr::TApp("FixedBuffer".into(), vec![TypeExpr::TName("Double".into())]),
        ],
        Box::new(TypeExpr::TApp(
            "FixedBuffer".into(),
            vec![TypeExpr::TName("Double".into())],
        )),
    );
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let sig = ffi_sig_from_typeexpr(&env, "biquad", &te, catalog(&env)).expect("FFI sig");
    // `biquad` is the LOWPASS variant by identity now, so it takes
    // (cutoff, q, gain_db, input) — the filter type is no longer a parameter.
    assert_eq!(sig.params.len(), 4);
    // A parameter's TYPE is the value type its spelling denotes; its boundary
    // ROLE is read off it.
    assert_eq!(
        sig.params,
        vec![
            // The catalog builds `Con("Double", [])`, so the expectation must be
            // the same spelling — `ValueTy::Double` is one type written as an
            // internal leaf, and comparing against it only passed while the
            // catalog emitted that leaf.
            ValueTy::double_ty(&env),
            ValueTy::double_ty(&env),
            ValueTy::double_ty(&env),
            ValueTy::buffer_ty(&env, ValueTy::double_ty(&env)),
        ]
    );
    assert_eq!(
        sig.roles(&env),
        vec![
            Some(FfiSlot::Scalar),
            Some(FfiSlot::Scalar),
            Some(FfiSlot::Scalar),
            Some(FfiSlot::Buffer),
        ]
    );
    assert_eq!(sig.param_names, vec!["cutoff", "q", "gain_db"]);
}

#[test]
fn foreign_sig_from_parser_flat_curried_form() {
    // The parser emits a FLAT `TFunc(args: Vec, ret)` for carried arrows
    // (`a -> b -> c -> r` → `TFunc([a, b, c], r)`, not nested one-arg-at-a-time).
    // Feed the real parser output into the descriptor to pin that compatibility.
    use crate::types::ffi::{ffi_sig_from_typeexpr, FfiSlot};

    let src = r"foreign biquad : Double -> Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double; main = 1.0;";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let sig = prog
        .decls
        .iter()
        .find_map(|d| match d {
            crate::ast::Decl::Foreign { sig, .. } => Some(sig),
            _ => None,
        })
        .expect(r"foreign biquad not found");
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let ffi = ffi_sig_from_typeexpr(&env, "biquad", sig, catalog(&env))
        .expect("FFI sig from parser output");
    assert_eq!(ffi.params.len(), 5);
    assert_eq!(
        ffi.roles(&env),
        vec![
            Some(FfiSlot::Scalar),
            Some(FfiSlot::Scalar),
            Some(FfiSlot::Scalar),
            Some(FfiSlot::Scalar),
            Some(FfiSlot::Buffer),
        ]
    );
}

#[test]
fn foreign_decl_registers_into_type_env() {
    // A foreign fn declaration registers its signature into TypeEnv::foreign_sigs
    // via the shared `register_decls` path (the same path inference phase 1 uses).
    // This is the compiler state Task 4 (infer foreign names) will consume.
    let src = r"
        foreign biquad : Double -> Double -> Double -> Double -> FixedBuffer Double -> FixedBuffer Double;
        main = 1.0;
    ";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    env.register_decls(&prog.decls);
    // The signature is read from the DECLARATION, in the module the test just
    // registered it into.
    let registered = env
        .module_named("<registered>")
        .expect("the test module was registered");
    let sig = env
        .foreign_sig("biquad", registered)
        .expect("biquad foreign sig registered");
    assert!(matches!(sig, crate::ast::TypeExpr::TFunc(..)));
}

#[test]
fn foreign_fn_types_as_signal_arrow() {
    // Task 13b: `gain : Double -> FixedBuffer Double -> FixedBuffer Double` with its
    // scalar params and the signal over the program input — in the unary value
    // model the arrow typing is gone, but the foreign fn over the input still
    // types as a value program (arity_in is always 0; arity_out is 1).
    // A LIBRARY module. `main = <signal expr>` is a probe binding here; a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, so the entry contract would answer about the entry instead of the
    // FFI typing these cases measure.
    let src = r"
        module Test where
        import Rill;
        foreign gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = gain 0.5 (square 0.0 1.0 0.0);
    ";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    // `decl_schemes["main"].ty` is the value type of the whole program (main).
    assert_eq!(typed.decl_schemes["main"].ty.arity_in(), 0);
    assert_eq!(typed.decl_schemes["main"].ty.arity_out(), 1);
}

#[test]
fn foreign_fn_wrong_arity_is_error() {
    // `onepole` takes 1 scalar + 1 signal = 2 args. Supplying a THIRD argument
    // is the over-application: the surplus meets the result, which is not a
    // function. (Supplying a scalar in the signal slot is a separate mismatch —
    // `Double` vs `FixedBuffer Double` — and is not the arity error.)
    // `bufferFromDouble` is declared by `RLC.base` and re-exported by `Rill`
    // (§5.2); with only the Prelude implicit, the source names the import.
    let src = r"
        import Rill (bufferFromDouble);
        foreign onepole : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = onepole 200.0 (bufferFromDouble 0.7) (bufferFromDouble 0.5);
    ";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    match crate::types::infer::infer_module(&prog, prog.mode) {
        Err(e) => {
            // The SURPLUS is now reported by the shared application rule, which
            // is the shape GHC 9.10.3 produces:
            //   "The function 'onepole' is applied to three visible arguments,
            //    but its type 'Double -> [Double] -> [Double]' has only two"
            // — the surplus applies to the RESULT, and the result is not a
            // function. Pinning the old "expects at most 2" phrase would demand
            // a diagnostic no reference compiler produces.
            let msg = e.to_string();
            assert!(
                msg.contains("more arguments than its type takes")
                    || msg.contains("expects at most 2")
                    || msg.contains("must be a function value"),
                "expected the over-application diagnostic, got: {msg}"
            );
        }
        Ok(_) => panic!("expected a type error for wrong arity"),
    }
}

/// Whether some instruction block contains `values` as a contiguous run of
/// `Double` literals (used to pin flattened record argument order).
fn ir_has_literal_sequence(ir: &crate::ir::Ir, values: &[f64]) -> bool {
    ir.entry_body()
        .map(|t| t.blocks_ref())
        .unwrap_or(&[])
        .iter()
        .chain(ir.fragments.iter().flat_map(|f| f.blocks_ref()))
        .any(|block| {
            let lits: Vec<f64> = block
                .instrs
                .iter()
                .filter_map(|i| match i {
                    crate::ir::Stmt::Let {
                        rhs: crate::ir::Rhs::Atom(crate::ir::Atom::Lit(crate::ir::Lit::Double(v))),
                        ..
                    } => Some(*v),
                    _ => None,
                })
                .collect();
            lits.windows(values.len())
                .any(|w| w.iter().zip(values).all(|(a, b)| (a - b).abs() < 1e-9))
        })
}

#[test]
fn foreign_fn_lowers_to_callblock() {
    // Lower `gain 0.5 _` and assert the IR contains a CallBlock referencing the
    // `gain` builtin with one signal input; the scalar param 0.5 is an ordinary
    // value-track argument (not a folded param).
    use crate::lower::lower_with_cafs;

    // A LIBRARY module. `main = <signal expr>` is a probe binding here; a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, so the entry contract would answer about the entry instead of the
    // FFI typing these cases measure.
    let src = r"
        module Test where
        import Rill;
        foreign gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = gain 0.5 (square 0.0 1.0 0.0);
    ";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let ir = lower_with_cafs(&typed).unwrap();
    assert!(
        ir.fragments
            .iter()
            .any(|f| f.builtin_symbol() == Some("gain")),
        "the foreign declaration must lower to a builtin fragment"
    );
    // The application is an ordinary closure + Apply chain: the scalar and
    // the signal input are arguments in application order, not folded into a
    // build-time recipe.
    let has_gain_closure = ir
        .entry_body()
        .expect("entry track")
        .blocks_ref()
        .iter()
        .flat_map(|b| &b.instrs)
        .chain(ir.fragments.iter().flat_map(|f| {
            f.blocks_ref().iter().flat_map(|b| &b.instrs)
        }))
        .any(|i| matches!(i, crate::ir::Stmt::Let { rhs: crate::ir::Rhs::Closure { fragment, .. }, .. } if ir.fragments[*fragment as usize].builtin_symbol() == Some("gain")));
    assert!(
        has_gain_closure,
        "the program must reference the `gain` builtin fragment through a closure"
    );
}

#[test]
fn foreign_fn_signal_slot_rejects_value() {
    // A VALUE-channel expression in a Signal slot is a type error (rate check).
    // Note: a bare Double literal is itself a Signal-rate constant signal
    // (0-in generator), so the rejection needs a genuine Value expression —
    // here a String literal in the trailing signal slot.
    let src = r#"
        foreign gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = gain 0.5 "oops";
    "#;
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    match crate::types::infer::infer_module(&prog, prog.mode) {
        // The rejection is what matters; the WORDING follows the shared
        // application rule now. GHC 9.10.3 reports the same fact as
        // "Couldn't match type '[Char]' with 'FixedBuffer Double'", i.e. a
        // component mismatch rather than a rate verdict, and so does rill
        // (`cannot unify value type String with Con("FixedBuffer", [Double])`).
        // Pinning the old "must be a signal" phrase would demand a diagnostic
        // no reference compiler produces.
        Err(e) => {
            let m = e.to_string();
            assert!(
                m.contains("FixedBuffer") || m.contains("must be a signal"),
                "expected the value-channel/`FixedBuffer` mismatch, got: {m}"
            );
        }
        Ok(_) => panic!("expected a type error for a value in a Signal slot"),
    }
}

#[test]
fn foreign_fn_runs_end_to_end() {
    use crate::ffi::ForeignRegistry;
    use rill_core::traits::Algorithm;
    use rill_core::traits::ParameterWrite;

    // A trivial gain builtin implemented in the test.
    struct Gain(f64);
    impl<T: rill_core::math::Transcendental> Algorithm<T> for Gain {
        fn process(
            &mut self,
            input: Option<&[T]>,
            output: &mut [T],
        ) -> rill_core::ProcessResult<()> {
            let x = input.unwrap_or(&[]);
            for (o, &i) in output.iter_mut().zip(x.iter()) {
                *o = i * T::from_f64(self.0);
            }
            Ok(())
        }
        fn reset(&mut self) {}
    }
    impl ParameterWrite for Gain {
        fn write_parameter(
            &mut self,
            name: &str,
            value: rill_core::traits::ParamValue,
        ) -> rill_core::ProcessResult<()> {
            match name {
                "gain" => {
                    self.0 = value.as_f32().map(f64::from).unwrap_or(1.0);
                    Ok(())
                }
                _ => Err(rill_core::ProcessError::parameter(format!(
                    "`{name}` is not a parameter of `gain`"
                ))),
            }
        }
    }

    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_block("gain", |params: &[f64], _sr: f32, _alloc| {
        Box::new(Gain(params.first().copied().unwrap_or(1.0)))
    });
    crate::register::register_foreign_generators(&mut ffi);

    // A LIBRARY module. `main = <signal expr>` is a probe binding here; a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, so the entry contract would answer about the entry instead of the
    // FFI typing these cases measure.
    let src = r"
        module Test where
        import Rill;
        foreign gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = gain 0.5 (square 0.0 1.0 0.0);
    ";
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert_eq!(out, [0.5, 0.5, 0.5, 0.5]);
}

#[test]
fn foreign_fn_not_registered_is_compile_error() {
    use crate::ffi::ForeignRegistry;

    let ffi = ForeignRegistry::<f32>::new();
    // A LIBRARY module. `main = <signal expr>` is a probe binding here; a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, so the entry contract would answer about the entry instead of the
    // FFI typing these cases measure.
    let src = r"
        module Test where
        import Rill;
        foreign gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = gain 0.5 (square 0.0 1.0 0.0);
    ";
    let err = match eval_with(src, "main", ffi).map(|_| ()) {
        Err(e) => e,
        Ok(()) => panic!("expected an error for an unregistered foreign builtin"),
    };
    assert!(
        err.to_string().contains("not registered"),
        "expected a 'not registered' error, got: {err}"
    );
}

#[test]
fn builtin_catalog_is_auto_registered() {
    // `sine` resolves WITHOUT a user-written `foreign fn` declaration — the
    // inline builtin catalog auto-registers the declaration into
    // `TypeEnv::foreign_sigs` (SP-3b Task 3). The generator list is a
    // 0-input IO program.
    let src = r#"
        module Test where
        import Rill;
        main = sine 440.0 1.0 0.0;
    "#;
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    assert_eq!(typed.decl_schemes["main"].ty.arity_in(), 0);
    assert_eq!(typed.decl_schemes["main"].ty.arity_out(), 1);
}

#[test]
fn signal_input_builtin_legacy_call_style_sugar() {
    // Task 13b: the legacy `_ : onepole 200.0 0.7` combinator style is removed;
    // the same signal-input builtin now applies as an ordinary value function
    // over the program input. This pins the value-model typing.
    // A LIBRARY module. `main = <signal expr>` is a probe binding here; a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, so the entry contract would answer about the entry instead of the
    // FFI typing these cases measure.
    // A LOCALLY DECLARED `foreign fn` under a name of its own.
    //
    // It must not be `onepole`: `Rill` exports that name, so restating it here
    // makes the occurrence AMBIGUOUS (§5.5.2), and GHC 9.10.3 refuses exactly
    // that — measured: a local `foo` beside an imported `foo` is
    // `Ambiguous occurrence 'foo'`, naming both. A distinct name keeps the
    // question this test asks (does a program's OWN `foreign` declaration type a
    // call?) while `square` still comes from the imported catalog.
    let src = r"
        module Test where
        import Rill;
        foreign my_ff : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = my_ff 200.0 (square 0.0 1.0 0.0);
    ";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    assert_eq!(typed.decl_schemes["main"].ty.arity_in(), 0);
    assert_eq!(typed.decl_schemes["main"].ty.arity_out(), 1);
}

// Task 13b: the following tests were removed with the signal surface syntax —
// each exercised a construct that no longer exists in the unary value model, so
// there is no value-model equivalent to preserve:
//
//   combinator_sugar_binds_delay_lhs           — the `@` delay combinator
//   combinator_sugar_binds_loop_operand        — the `~` loop/feedback combinator
//   combinator_sugar_binds_merge_operand       — the `:` / `:>` channel merge
//   combinator_sugar_binds_split_operand       — the `<:` / `:` channel split
//   combinator_sugar_binds_par_operand_with_two_signals
//                                              — parallel two-signal wiring
//   combinator_sugar_binds_gain_scalar_only_call
//                                              — the wire-counting sugar pass
//   combinator_sugar_does_not_double_bind_positional_call
//                                              — the positional wire sugar
//   foreign_fn_multi_signal_wires_distinct_inputs
//                                              — multi-channel signal routing
//
// The surviving `combinator_sugar_*` tests below cover the value-model
// equivalents (partial application applied to a constant buffer).

#[test]
fn combinator_sugar_binds_both_seq_operands() {
    // Task 13b: the `:` sequential combinator is removed; two signal-input
    // builtins in sequence (`onepole 200.0 0.7` then `onepole 1000.0 0.9`)
    // now compose as nested `map`s over the program input. The program types
    // as a value program (arity_in 0, arity_out 1).
    let src = r#"
        module Test where
        import Rill;
        main = onepole 1000.0 (onepole 200.0 (square 0.0 1.0 0.0));
    "#;
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    assert_eq!(typed.decl_schemes["main"].ty.arity_in(), 0);
    assert_eq!(typed.decl_schemes["main"].ty.arity_out(), 1);
}

#[test]
fn combinator_sugar_rewrites_where_block_defs() {
    // Task 13b: the combinator desugar pass is gone; a where-block def is now
    // inferred as its own def group in the value model. The def carries the
    // whole value program (FFI effect over the input), and the program types
    // as a value program.
    let src = r#"
        module Test where
        import Rill;
        main = x where { x = onepole 200.0 (square 0.0 1.0 0.0); }
    "#;
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    assert_eq!(typed.decl_schemes["main"].ty.arity_in(), 0);
    assert_eq!(typed.decl_schemes["main"].ty.arity_out(), 1);
}

#[test]
fn combinator_sugar_lowers_positionally() {
    // Task 13b: the `_ :` combinator desugar is gone; the FFI lowering path is
    // now driven by the canonical value form. `onepole 200.0 0.7` mapped over
    // the input folds the scalars and wires one signal input through lowering.
    use crate::lower::lower_with_cafs;

    let src = r#"
        module Test where
        import Rill;
        main = onepole 200.0 (square 0.0 1.0 0.0);
    "#;
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let ir = lower_with_cafs(&typed).unwrap();
    assert!(ir
        .fragments
        .iter()
        .any(|f| f.builtin_symbol() == Some("onepole")));
}

#[test]
fn builtin_catalog_registers_record_data_types() {
    // The record types the catalog's record-param builtin (`eq_parametric`)
    // needs register as `data` declarations, owned by the module that declares
    // them. The shape is read through OWNERSHIP: `data_of` from the catalog.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let catalog = env.module_named("Rill").expect("the FFI catalog exists");
    for name in ["EqBand", "EqConfig"] {
        assert!(
            env.data_of(name, catalog).is_some(),
            "catalog data type `{name}` must be registered"
        );
    }
    // `EqConfig = { bands: List EqBand }` — the `List EqBand` field must survive
    // the phase-2 value-type conversion as an App of the nested record name.
    match env.data_of("EqConfig", catalog) {
        Some(crate::types::ty::DataInfo::Data(ctors)) => {
            let ctor = ctors.first().expect("a product declares one constructor");
            assert_eq!(ctor.fields.len(), 1);
            assert!(matches!(
                &ctor.fields[0].ty,
                crate::types::ty::ValueTy::Con(head, _, args)
                    if head.is(&env, crate::types::ty::LIST_TY) && args.len() == 1
            ));
        }
        other => panic!("EqConfig must be a record, got {other:?}"),
    }
}

#[test]
fn ffi_sig_param_names_filled_from_catalog_table() {
    // The name table (mirroring legacy `BuiltinSig::param_names`) supplies
    // display names for scalar params in declaration order.
    use crate::ast::TypeExpr;
    use crate::types::ffi::ffi_sig_from_typeexpr;

    let out = TypeExpr::TApp("FixedBuffer".into(), vec![TypeExpr::TName("Double".into())]);
    let f = |n: &str| TypeExpr::TName(n.into());
    let fb = |n: &str| TypeExpr::TApp(n.into(), vec![TypeExpr::TName("Double".into())]);

    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let sig = ffi_sig_from_typeexpr(
        &env,
        "sine",
        &TypeExpr::TFunc(
            vec![f("Double"), f("Double"), f("Double")],
            Box::new(out.clone()),
        ),
        catalog(&env),
    )
    .expect("sine FFI sig");
    assert_eq!(sig.param_names, vec!["freq", "amp", "phase"]);

    let sig = ffi_sig_from_typeexpr(
        &env,
        "biquad",
        &TypeExpr::TFunc(
            // (cutoff, q, gain_db, input) — the filter TYPE is the built-in's
            // identity now, so it contributes no scalar slot.
            vec![f("Double"), f("Double"), f("Double"), fb("FixedBuffer")],
            Box::new(out.clone()),
        ),
        catalog(&env),
    )
    .expect("biquad FFI sig");
    assert_eq!(sig.param_names, vec!["cutoff", "q", "gain_db"]);

    let sig = ffi_sig_from_typeexpr(
        &env,
        "eq_parametric",
        &TypeExpr::TFunc(vec![f("EqConfig"), fb("FixedBuffer")], Box::new(out)),
        catalog(&env),
    )
    .expect("eq_parametric FFI sig");
    // eq_parametric's record config has no scalar display names — the record
    // flattens through its schema at lowering.
    assert!(sig.param_names.is_empty());
}

#[test]
fn ffi_sig_param_names_fallback_to_index_for_unknown() {
    // A builtin not in the name table gets index-based names (param0, param1…)
    // so host/tooling inspection sees stable index-based scalar names (neither
    // lowering nor seat-time binding reads these names — both are positional).
    use crate::ast::TypeExpr;
    use crate::types::ffi::ffi_sig_from_typeexpr;

    let te = TypeExpr::TFunc(
        vec![
            TypeExpr::TName("Double".into()),
            TypeExpr::TName("Double".into()),
            TypeExpr::TApp("FixedBuffer".into(), vec![TypeExpr::TName("Double".into())]),
        ],
        Box::new(TypeExpr::TApp(
            "FixedBuffer".into(),
            vec![TypeExpr::TName("Double".into())],
        )),
    );
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let sig = ffi_sig_from_typeexpr(&env, "not_a_catalog_builtin", &te, catalog(&env)).unwrap();
    assert_eq!(sig.param_names, vec!["param0", "param1"]);
}

#[test]
fn ffi_record_schema_bandlist_field() {
    // Follow-up B (Task 4 review): `EqConfig = { bands: List EqBand }` — the
    // list-of-record field must be representable in the schema, not silently
    // dropped.
    //
    // The schema states the field's TYPE, and the consumer reads "one band's
    // worth of slots per element" off it. There is no separate kind to disagree
    // with the type.
    use crate::types::ffi::ffi_record_schema;

    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let eq = ffi_record_schema(&env, "EqConfig", catalog(&env)).expect("EqConfig schema");
    assert_eq!(eq.fields.len(), 1);
    let field = &eq.fields[0];
    assert_eq!(field.name, "bands");
    assert!(
        matches!(&field.ty, ValueTy::Con(_, _, args) if args.len() == 1),
        "`bands` must be a list type, got {:?}",
        field.ty
    );
    assert!(field.default.is_none(), "`bands` declares no default");
    // The band schema itself carries its own fields and legacy defaults.
    let band = ffi_record_schema(&env, "EqBand", catalog(&env)).expect("EqBand schema");
    let described: Vec<(&str, Option<f64>)> = band
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.default))
        .collect();
    assert_eq!(
        described,
        vec![
            ("freq", Some(1000.0)),
            ("q", Some(1.0)),
            ("gain_db", Some(0.0)),
            ("band_type", Some(0.0)),
        ]
    );
    // Each field's TYPE is the one its declaration wrote — `Double`/`Int` as
    // the registry spells them, so the flatten and the type cannot disagree.
    assert!(env.is_double_ty(&band.fields[0].ty));
    assert!(env.is_int_ty(&band.fields[3].ty));
}

#[test]
fn record_default_ffi_applies() {
    // Follow-up A end-to-end: omitted BAND fields in a `bands` list must apply
    // the legacy `EqBand` defaults (`freq: 1000.0`) — not silently 0.0.
    let src = r#"
        module Test where
        import Rill;
        main = eq_parametric (EqConfig { bands = [ EqBand { q = 2.0 } ] }) (square 0.0 1.0 0.0);
    "#;
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let ir = crate::lower::lower_with_cafs(&typed).unwrap();
    assert!(ir
        .fragments
        .iter()
        .any(|f| f.builtin_symbol() == Some("eq_parametric")));
    assert!(
        ir_has_literal_sequence(&ir, &[1000.0, 2.0, 0.0, 0.0]),
        "flattened record arguments must reach the host call in schema order"
    );
}

#[test]
fn band_list_flattens_band_fields() {
    // Follow-up B end-to-end: `eq_parametric (EqConfig { bands: [ { freq: 1000.0, q: 1.0,
    // gain_db: 0.0, band_type: 0 } ] }` flattens each band's fields in schema
    // order into the folded param list.
    let src = r#"
        module Test where
        import Rill;
        main = eq_parametric (EqConfig { bands = [ EqBand { freq = 1000.0, q = 1.0, gain_db = 0.0, band_type = 0 } ] }) (square 0.0 1.0 0.0);
    "#;
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let ir = crate::lower::lower_with_cafs(&typed).unwrap();
    assert!(ir
        .fragments
        .iter()
        .any(|f| f.builtin_symbol() == Some("eq_parametric")));
    assert!(
        ir_has_literal_sequence(&ir, &[1000.0, 1.0, 0.0, 0.0]),
        "band fields must flatten into the host call in schema order"
    );
}

// --- SP-3b Task 9: rill-core-model FFI E2E (analog_moog) ---

#[cfg(feature = "model")]
#[test]
fn analog_moog_ffi_end_to_end() {
    // `analog_moog` is in the catalog (Task 3b); `register_foreign_model`
    // registers the WDF MoogLadder factory (moved from rill-core-model,
    // SP-3b Task 9), so the combinator call compiles and runs through the
    // FFI path.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_model;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_model(&mut ffi);

    let src = r#"main = analog_moog 500.0 0.7 (square 0.0 1.0 0.0)"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| v.is_finite()),
        "analog_moog output must be finite, got {out:?}"
    );
}

// --- SP-3b Task 7: EQ FFI E2E (graphic_eq / eq_parametric) ---

#[cfg(feature = "dsp")]
#[test]
fn eq_parametric_ffi_end_to_end() {
    // `eq_parametric` with a `bands` list — the BandList flattening (Follow-up
    // B) feeds the factory's per-band params. A unity-gain peak band passes
    // the first sample unchanged (b0 = 1); the run proves the band config
    // reached the factory.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_eq;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_eq(&mut ffi);
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"
        module Test where
        import Rill;
        main = eq_parametric (EqConfig { bands = [ EqBand { freq = 1000.0, q = 1.0, gain_db = 0.0, band_type = 0 } ] }) (square 0.0 1.0 0.0);
    "#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| v.is_finite()),
        "eq_parametric output must be finite, got {out:?}"
    );
    assert!(
        (out[0] - 1.0).abs() < 1e-5,
        "unity-gain peak band: first sample must pass unchanged, got out[0]={}",
        out[0]
    );
}

#[test]
fn foreign_param_names_never_fallback_to_index_for_catalog() {
    // Follow-up C: every catalog builtin with scalar params must have real
    // display names — a missed `foreign_param_names` entry would silently fall
    // back to param0/param1 and corrupt the param ordering.
    use crate::types::ffi::{ffi_sig_from_typeexpr, FfiSlot};

    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let mut scalar_builtins = 0usize;
    let catalog_mod = catalog(&env);
    let foreign: Vec<(String, crate::ast::TypeExpr)> = env
        .modules
        .get(&catalog_mod)
        .into_iter()
        .flat_map(|m| m.bodies.iter())
        .filter_map(|d| match d {
            crate::ast::Decl::Foreign { name, sig, .. } => Some((name.clone(), sig.clone())),
            _ => None,
        })
        .collect();
    for (name, te) in &foreign {
        let Some(sig) = ffi_sig_from_typeexpr(&env, name, te, catalog(&env)) else {
            continue;
        };
        let n_scalar = sig
            .roles(&env)
            .iter()
            .filter(|r| matches!(r, Some(FfiSlot::Scalar)))
            .count();
        if n_scalar == 0 {
            continue;
        }
        scalar_builtins += 1;
        let names = sig.param_names.clone();
        assert_eq!(
            names.len(),
            n_scalar,
            "catalog builtin `{name}` must name every scalar param"
        );
        assert!(
            names.iter().all(|n| !n.starts_with("param")),
            "catalog builtin `{name}` must have real param names, got {names:?}"
        );
    }
    assert!(
        scalar_builtins > 0,
        "catalog must contain scalar-param builtins to guard against drift"
    );
}

#[cfg(feature = "dsp")]
#[test]
fn digital_effects_ffi_end_to_end() {
    // `delay` is in the catalog (Task 3b); `register_foreign_digital_effects`
    // registers its factory, so `_ : delay …` compiles and runs through the FFI
    // path. The algorithm lives in rill-digital-effects (algorithms-only).
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_digital_effects;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_digital_effects(&mut ffi);
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"
        module Test where
        import Rill;
        main = delay 0.1 0.3 0.5 (square 0.0 1.0 0.0);
    "#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    // Fresh delay line: wet = 0, so the first block is the dry path at mix 0.5.
    assert!(
        (out[0] - 0.5).abs() < 1e-6,
        "delay dry path: out[0]={}",
        out[0]
    );
}

#[cfg(feature = "dsp")]
#[test]
fn digital_effects_distortion_runs() {
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_digital_effects;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_digital_effects(&mut ffi);
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"
        module Test where
        import Rill;
        main = distortion 2.0 1.0 (square 0.0 1.0 0.0);
    "#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    // Soft-clip: tanh(2.0) with output gain 1.0.
    let expected = 2.0f32.tanh();
    assert!(
        (out[0] - expected).abs() < 1e-4,
        "distortion soft-clip: out[0]={} expected ~{expected}",
        out[0]
    );
}

// NOTE — DELETED (Class 2, re-run surface removed):
//   digital_effects_delay_live_param_reaches_algorithm — a regression pinning
//   that the FFI wrapper's `set_param` routes a live SetParameter
//   (`delay ?t 0.0 1.0`) into the algorithm across 3+ ticks. `test_eval` runs
//   exactly once and cannot inject a parameter, so both the default-delay tap
//   and the SetParameter(t, 0.3) re-tick assertions are unrepresentable.

#[cfg(feature = "dsp")]
#[test]
fn digital_effects_limiter_runs() {
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_digital_effects;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_digital_effects(&mut ffi);
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"
        module Test where
        import Rill;
        main = limiter (-6.0) 0.1 (square 0.0 1.0 0.0);
    "#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    // Lookahead warm-up: the limiter passes the first `lookahead_samples` (220)
    // unchanged, so the 4-sample block is a passthrough.
    assert_eq!(out, [1.0, 1.0, 1.0, 1.0]);
}

#[cfg(feature = "dsp")]
#[test]
fn generators_ffi_end_to_end() {
    // `sine` is in the catalog; a registered factory makes it run. The FFI
    // registry holds rill-lang's own generator/integrator wrappers around the
    // rill-core-dsp algorithms (SP-3b Task 6) — the same factories the legacy
    // registry served.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_generators;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_generators(&mut ffi);

    let src = r#"main = sine 440.0 1.0 0.0;"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    // Sine at t=0, amp 1.0, phase 0.0: starts at 0.0 and rises.
    assert_eq!(out[0], 0.0);
    // Sample 1 must follow sin(2π·f·n/sr + phase) — the oscillator's actual
    // formula (BasicOscillator::scalar_sine: phase·2π → sin → ·amp). A silent
    // oscillator (or a phase-agnostic stub) would leave this 0.0.
    let expected = (std::f32::consts::PI * 2.0 * (440.0f32 / 44100.0f32)).sin();
    assert!(
        (out[1] - expected).abs() < 1e-3,
        "sine sample 1 must oscillate at the requested freq/amp: out[1]={}, expected ~{expected}",
        out[1]
    );
}

#[cfg(feature = "dsp")]
#[test]
fn saw_ffi_end_to_end() {
    // `saw` is a 0-in catalog builtin; the registered factory must run it. A
    // band-limited saw starts at phase 0 → raw `2·0 - 1 = -1.0` (amp 1.0).
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_generators;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_generators(&mut ffi);

    let src = r#"main = saw 440.0 1.0 0.0;"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        (out[0] + 1.0).abs() < 1e-6,
        "saw at phase 0 must be -amp: out[0]={}",
        out[0]
    );
    assert!(out.iter().all(|s| s.is_finite()));
}

#[cfg(feature = "dsp")]
#[test]
fn square_ffi_end_to_end() {
    // `square` at phase 0 (phase < 0.5) outputs +amp = 1.0; the 440 Hz
    // frequency stays well inside the first half-period for a 4-sample block.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_generators;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_generators(&mut ffi);

    let src = r#"main = square 440.0 1.0 0.0;"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        (out[0] - 1.0).abs() < 1e-6,
        "square at phase 0 must be +amp: out[0]={}",
        out[0]
    );
    assert!(out.iter().all(|s| s.is_finite()));
}

#[cfg(feature = "dsp")]
#[test]
fn triangle_ffi_end_to_end() {
    // `triangle` at phase 0: |0 - 0.5|·4 - 1 = 1.0 (amp 1.0).
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_generators;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_generators(&mut ffi);

    let src = r#"main = triangle 440.0 1.0 0.0;"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        (out[0] - 1.0).abs() < 1e-6,
        "triangle at phase 0 must be +amp: out[0]={}",
        out[0]
    );
    assert!(out.iter().all(|s| s.is_finite()));
}

#[cfg(feature = "dsp")]
#[test]
fn noise_ffi_end_to_end() {
    // `noise_pink 0.5` — pink noise, amp 0.5 (deterministic fixed seed). White
    // noise is essentially never all-zero for a 64-sample block; the assertion
    // only requires non-all-zero + finite + within the ±1 amplitude bound.
    //
    // The COLOUR is the built-in's identity, not a parameter — the tree already
    // spelled waveforms that way (`sine`/`saw`/`square`/`triangle`).
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_generators;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_generators(&mut ffi);

    let src = r#"main = noise_pink 0.5;"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 64];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        out.iter().any(|&s| s != 0.0),
        "noise must produce non-zero samples, got all zeros"
    );
    assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
}

#[cfg(feature = "dsp")]
#[test]
fn leaky_integrator_ffi_end_to_end() {
    // `leaky_integrator` is a 1→1 catalog builtin: out[n] = x[n] + coeff·out[n-1].
    // With coeff 0.5 and a constant-1 input, the running sum is exact.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_generators;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_generators(&mut ffi);

    let src = r#"main = leaky_integrator 0.5 (square 0.0 1.0 0.0);"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    let expected = [1.0, 1.5, 1.75, 1.875];
    assert!(
        out.iter()
            .zip(expected.iter())
            .all(|(&o, &e)| (o - e).abs() < 1e-6),
        "leaky_integrator(0.5) over ones: got {out:?}, expected {expected:?}"
    );
}

#[cfg(feature = "dsp")]
#[test]
fn lowpass_ffi_end_to_end() {
    // `register_foreign_filters` is the only FFI register fn with zero direct
    // coverage — this exercises its `lowpass` factory (cutoff, q) end-to-end.
    // A lowpass at 1000 Hz on a DC step (all-ones): the filter starts from a
    // zero state, so the first samples are far below the 1.0 input (transient
    // attenuation toward the unity DC gain). A passthrough/identity builtin
    // would emit 1.0 immediately.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_filters;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_filters(&mut ffi);
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"main = lowpass 1000.0 0.7 (square 0.0 1.0 0.0);"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 64];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|s| s.is_finite()),
        "lowpass output must be finite, got {out:?}"
    );
    assert!(
        (0.0..0.1).contains(&out[0]),
        "lowpass step transient must start near zero (b0 ≈ 0.0046), got out[0]={}",
        out[0]
    );
}

#[cfg(feature = "dsp")]
#[test]
fn biquad_ffi_end_to_end() {
    // The general `biquad` factory (type/cutoff/q/gain_db). type 0 = LowPass at
    // 1000 Hz, q 0.7 — same step-transient behaviour as `lowpass`.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_filters;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_filters(&mut ffi);
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"main = lowpass 1000.0 0.7 (square 0.0 1.0 0.0);"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 64];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|s| s.is_finite()),
        "biquad output must be finite, got {out:?}"
    );
    assert!(
        (0.0..0.1).contains(&out[0]),
        "biquad(lowpass 1000 Hz) step transient must start near zero, got out[0]={}",
        out[0]
    );
}

#[cfg(feature = "dsp")]
#[test]
fn integrator_ffi_end_to_end() {
    // `integrator` is a 1→1 running-sum builtin registered as an FFI Block
    // factory; the combinator-sugar `+ ~ _` desugars to it.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_generators;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_generators(&mut ffi);

    let src = r#"main = integrator (square 0.0 1.0 0.0);"#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
}

// --- SP-3b Task 12 follow-up: eq 2+ bands ---

#[cfg(feature = "dsp")]
#[test]
fn eq_parametric_ffi_two_bands() {
    // `eq_parametric` with TWO bands: the BandList flattening must feed both
    // bands' params to the factory in order (2·4 = 8 f64s) and run finite.
    use crate::ffi::ForeignRegistry;
    use crate::register::register_foreign_eq;

    let mut ffi = ForeignRegistry::<f32>::new();
    register_foreign_eq(&mut ffi);
    crate::register::register_foreign_generators(&mut ffi);

    let src = r#"
        module Test where
        import Rill;
        main = eq_parametric (EqConfig { bands = [
            EqBand { freq = 1000.0, q = 1.0, gain_db = 0.0, band_type = 0 },
            EqBand { freq = 3000.0, q = 1.0, gain_db = -3.0, band_type = 4 }
        ] }) (square 0.0 1.0 0.0);
    "#;
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| v.is_finite()),
        "2-band eq_parametric output must be finite, got {out:?}"
    );
}

/// An identity algorithm: copies the input slice into the output slice.
struct TestIdentity;

impl<T: rill_core::math::Transcendental> rill_core::traits::Algorithm<T> for TestIdentity {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> rill_core::ProcessResult<()> {
        match input {
            Some(i) => {
                let n = output.len().min(i.len());
                output[..n].copy_from_slice(&i[..n]);
                if n < output.len() {
                    output[n..].fill(T::ZERO);
                }
            }
            None => output.fill(T::ZERO),
        }
        Ok(())
    }
    fn reset(&mut self) {}
}

impl rill_core::traits::ParameterWrite for TestIdentity {
    fn write_parameter(
        &mut self,
        _name: &str,
        _value: rill_core::traits::ParamValue,
    ) -> rill_core::ProcessResult<()> {
        Ok(())
    }
}

#[test]
fn a_generator_buffer_still_has_all_samples_after_the_boundary_change() {
    let mut ffi = ForeignRegistry::<f32>::new();
    crate::register::register_foreign_generators(&mut ffi);
    let prog = eval_with("module Test where\nimport Rill;", "sine 440.0 0.5 0.0", ffi).unwrap();
    let r = prog.result().expect("buffer result");
    let mut out = [0.0f32; 256];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(out.iter().any(|&x| x != 0.0));
}

#[test]
fn a_foreign_algorithm_receives_and_writes_exactly_n_samples() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct Probe {
        seen_in: Arc<AtomicUsize>,
        seen_out: Arc<AtomicUsize>,
    }
    impl<T: rill_core::math::Transcendental> rill_core::traits::Algorithm<T> for Probe {
        fn process(
            &mut self,
            input: Option<&[T]>,
            output: &mut [T],
        ) -> rill_core::ProcessResult<()> {
            self.seen_in
                .store(input.map(|s| s.len()).unwrap_or(0), Ordering::Relaxed);
            self.seen_out.store(output.len(), Ordering::Relaxed);
            output.fill(T::ZERO);
            Ok(())
        }
        fn reset(&mut self) {}
    }
    impl rill_core::traits::ParameterWrite for Probe {
        fn write_parameter(
            &mut self,
            _name: &str,
            _value: rill_core::traits::ParamValue,
        ) -> rill_core::ProcessResult<()> {
            Ok(())
        }
    }

    let seen_in = Arc::new(AtomicUsize::new(0));
    let seen_out = Arc::new(AtomicUsize::new(0));
    let (i2, o2) = (Arc::clone(&seen_in), Arc::clone(&seen_out));
    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_block("probe_len", move |_p, _sr, _alloc| {
        Box::new(Probe {
            seen_in: Arc::clone(&i2),
            seen_out: Arc::clone(&o2),
        })
    });
    let src = "module Test where\nimport Rill;\nforeign probe_len : FixedBuffer Double -> FixedBuffer Double;\nmain = probe_len (bufferFromDouble 0.5);";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    let w = eval_with(decls, expr, ffi).expect("runs");
    assert_eq!(
        seen_out.load(Ordering::Relaxed),
        256,
        "Algorithm::process must be called with the block length"
    );
    assert_eq!(
        seen_in.load(Ordering::Relaxed),
        seen_out.load(Ordering::Relaxed),
        "input and output slice lengths delivered to Algorithm::process must agree"
    );
    assert!(w.result().is_some());
}

#[test]
fn a_thunked_buffer_operand_still_reaches_a_complete_mode_foreign_call() {
    let src = "module Test where\nimport Rill;\nforeign gain_all : Double -> FixedBuffer Double -> FixedBuffer Double;\nmain = gain_all 1.0 (bufferFromDouble 2.0);";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_block("gain_all", |_p, _sr, _alloc| Box::new(TestIdentity));
    let w = eval_mode::<256>(decls, expr, ffi, crate::mode::Mode::Complete).expect("runs");
    let r = w.result().expect("buffer result");
    let mut out = [0.0f32; 256];
    assert!(w.copy_buffer(r, &mut out));
    assert!(out.iter().all(|&x| (x - 2.0).abs() < 1e-6));
}

#[test]
fn an_exhausted_page_pool_latches_a_fault_instead_of_panicking() {
    // 4096 bytes lets seating finish (arena slots + payload pages) but not a
    // 1024-byte output buffer page on top: applying the foreign built-in takes
    // a buffer page, so the pool's refusal must surface as a clean error, not
    // a panic.
    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_block("idb", |_p, _sr, _alloc| Box::new(TestIdentity));
    let src = "module Test where\nimport Rill;\nforeign idb : FixedBuffer Double -> FixedBuffer Double;\nmain = idb (bufferFromDouble 0.0);";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    let ir =
        crate::compile_eval::<f32, 256>(decls, expr, crate::mode::Mode::Complete).expect("lowers");
    let mut world = crate::vm::Vm::<f32, 256>::new(crate::WorldConfig {
        ffi: Some(ffi),
        page_limit_bytes: 4096,
        ..Default::default()
    });
    let err = crate::test_eval(&ir, &mut world)
        .expect_err("an exhausted page source must report a clean error");
    let msg = err.to_string();
    assert!(
        msg.contains("exhausted") || msg.contains("capacity"),
        "expected a resource-exhaustion error, got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// Host FFI capability context (Task 6)
// ---------------------------------------------------------------------------

#[test]
fn host_fn_receives_capability_context_and_returns_values() {
    use crate::ffi::{ForeignRegistry, HostResult};
    use rill_core::traits::ParamValue;

    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_fn("host_level", 0, |call| {
        let level = call
            .params
            .get("level")
            .and_then(ParamValue::as_f32)
            .unwrap_or(0.0);
        Ok(HostResult::Scalar(level as f64))
    });
    let src = r#"
        module Test where
        import Rill;
        foreign "host_level" host_level : Double;
        main = do { write (Just (show host_level)) stdout; return () };
    "#;
    let mut runner = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(ffi),
            params: rill_core::Params::new(44_100.0).with("level", ParamValue::Float(2.5)),
            ..Default::default()
        },
    )
    .expect("compile host function");
    runner.run().expect("run host function");
    assert_eq!(runner.stdout(), ["2.5"]);
}

#[test]
fn host_ctor_returning_builtin_applies_to_buffer() {
    use crate::ffi::{ForeignRegistry, HostResult};
    use rill_core::traits::{Algorithm, ParameterWrite};

    struct Gain(f64);
    impl<T: rill_core::math::Transcendental> Algorithm<T> for Gain {
        fn process(
            &mut self,
            input: Option<&[T]>,
            output: &mut [T],
        ) -> rill_core::ProcessResult<()> {
            let x = input.unwrap_or(&[]);
            for (o, &i) in output.iter_mut().zip(x.iter()) {
                *o = i * T::from_f64(self.0);
            }
            Ok(())
        }
        fn reset(&mut self) {}
    }
    impl ParameterWrite for Gain {
        fn write_parameter(
            &mut self,
            _name: &str,
            _value: rill_core::traits::ParamValue,
        ) -> rill_core::ProcessResult<()> {
            Ok(())
        }
    }

    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_ctor("host_gain", 1, |call| {
        let gain = match call.args.first() {
            Some(crate::ffi::HostArg::Scalar(v)) => *v,
            _ => {
                return Err(crate::ir::Fault::User {
                    message: "host_gain expects a scalar".into(),
                })
            }
        };
        Ok(HostResult::Builtin(Box::new(Gain(gain))))
    });
    crate::register::register_foreign_generators(&mut ffi);
    let src = r#"
        module Test where
        import Rill;
        foreign "host_gain" host_gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        main = host_gain 0.5 (square 0.0 1.0 0.0);
    "#;
    let (decls, expr) = src.rsplit_once("main = ").expect("main binding");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi).expect("compile host ctor");
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert_eq!(out, [0.5, 0.5, 0.5, 0.5]);
}

#[test]
fn off_rill_heap_resource_is_owned_and_freed() {
    use crate::backend::registry::{invoke, ProgramView};
    use crate::ffi::{ForeignRegistry, HostResult};
    use crate::program::WorldConfig;
    use crate::vm::Vm;
    use std::sync::Arc;

    struct Resource {
        _bytes: Vec<u8>,
    }
    let resource = Arc::new(Resource {
        _bytes: vec![1, 2, 3, 4],
    });
    let held = Arc::clone(&resource);
    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_fn("host_resource", 0, move |_| {
        Ok(HostResult::Opaque(
            Arc::clone(&held) as Arc<dyn std::any::Any + Send + Sync>
        ))
    });
    let ir =
        crate::compile_eval::<f32, 256>("", "1.0", crate::mode::Mode::Complete).expect("compile");
    let mut vm = Vm::<f32, 256>::new(WorldConfig {
        ffi: Some(ffi),
        ..Default::default()
    });
    vm.seat(&ir).expect("seat");
    let out = invoke("host_resource", ProgramView::Legacy(&ir), &mut vm, &[]);
    let r = match out {
        crate::backend::stg::runtime::PrimResult::Value(r) => r,
        _ => panic!("host_resource must return a value"),
    };
    assert!(
        matches!(
            vm.heap.arena.get(r),
            Some(crate::arena::Value::HostOpaque(_))
        ),
        "a host Opaque result must be an ordinary arena value owning its Arc"
    );
    drop(vm);
    assert_eq!(
        Arc::strong_count(&resource),
        1,
        "dropping the world/value must release the off-rill-heap resource"
    );
}

#[test]
fn pure_entry_has_no_io_capability() {
    use crate::backend::registry::{invoke, ProgramView};
    use crate::ffi::{Capabilities, ForeignRegistry, HostResult};
    use crate::program::WorldConfig;
    use crate::vm::Vm;

    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_fn_with_capabilities("pure_probe", 0, Capabilities::Pure, |call| {
        assert_eq!(call.capabilities, Capabilities::Pure);
        assert!(call.io.is_none(), "a pure entry must not receive io");
        assert!(
            call.memory.is_none(),
            "a pure entry must not receive memory"
        );
        Ok(HostResult::Scalar(3.0))
    });
    let ir =
        crate::compile_eval::<f32, 256>("", "1.0", crate::mode::Mode::Realtime).expect("compile");
    let mut vm = Vm::<f32, 256>::new(WorldConfig {
        ffi: Some(ffi),
        ..Default::default()
    });
    vm.seat(&ir).expect("seat");
    let out = invoke("pure_probe", ProgramView::Legacy(&ir), &mut vm, &[]);
    let r = match out {
        crate::backend::stg::runtime::PrimResult::Value(r) => r,
        _ => panic!("pure_probe must return a value"),
    };
    assert_eq!(
        crate::backend::stg::prim::un_double(&vm.heap.arena, r),
        Some(3.0)
    );
}

#[test]
fn host_fn_runs_through_stg_machine() {
    use crate::backend::stg::materialize::double_payload;
    use crate::ffi::{ForeignRegistry, HostResult};
    use crate::mode::Mode;
    use crate::test_runner::TestRunner;
    use rill_core::traits::ParamValue;

    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_fn("host_level", 0, |call| {
        let level = call
            .params
            .get("level")
            .and_then(ParamValue::as_f32)
            .unwrap_or(0.0);
        Ok(HostResult::Scalar(level as f64))
    });
    let decls = r#"foreign "host_level" host_level : Double;"#;
    let mut runner = TestRunner::<f32, 256>::from_source(
        decls,
        "host_level + 1.0",
        Mode::Complete,
        crate::WorldConfig {
            ffi: Some(ffi),
            params: rill_core::Params::new(44_100.0).with("level", ParamValue::Float(2.5)),
            ..Default::default()
        },
    )
    .expect("compile host call");
    let v = runner.eval("entry").expect("evaluate host call");
    let m = runner.materialize(v).expect("materialize");
    assert_eq!(double_payload(&m), Some(3.5));
}

#[test]
fn host_block_registration_removed_or_unified() {
    use crate::ffi::{Capabilities, ForeignRegistry};

    // The compatibility block registration is an Env host entry through the
    // unified `register_fn`/`HostCall` path, not a separate factory table.
    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_block("block_probe", |_p, _sr, _alloc| Box::new(TestIdentity));
    assert!(ffi.is_host_entry("block_probe"));
    assert_eq!(
        ffi.host_capabilities("block_probe"),
        Some(Capabilities::Env),
        "a block factory is an env-capability host entry"
    );
    assert_eq!(
        ffi.host_arity("block_probe"),
        None,
        "the declaration's arity drives block registration"
    );
}
