//! Unboxed-tuple AST support (compiler-only `TUnboxedTuple1/2/3`,
//! `Pattern::UnboxedTuple1/2/3`) across the pattern walkers, inference, and the
//! compiler-module registration path.

use crate::ast::{Decl, Expr, ForeignBody, MatchArm, Module, Pattern, TypeExpr};
use crate::error::Span;
use crate::mode::Mode;
use crate::types::infer::{infer_module, TypedModule};
use crate::types::ty::{
    ModuleId, NameSpace, Resolution, Scheme, Ty, TypeEnv, ValueTy, COMPILER_MODULE,
    INTERNAL_ST_MODULE,
};

fn sp() -> Span {
    Span::new(0, 0)
}

fn int_t() -> TypeExpr {
    TypeExpr::TName("Int".to_string())
}

/// Build a library module with one `foreign` binding `probe` of type `t` and a
/// definition whose body is `case probe of { # pat -> body }`.
fn module_with_tuple_match(t: TypeExpr, pat: Pattern, body: Expr) -> Module {
    Module {
        module: Some("Test".to_string()),
        exports: None,
        export_members: Vec::new(),
        imports: Vec::new(),
        decls: vec![
            Decl::Foreign {
                module: ModuleId::default(),
                name: "probe".to_string(),
                sig: TypeExpr::TFunc(vec![], Box::new(t)),
                body: ForeignBody::Host {
                    symbol: "probe".to_string(),
                },
                span: sp(),
            },
            Decl::Eval {
                module: ModuleId::default(),
                name: "use".to_string(),
                body: Expr::Match {
                    scrutinee: Box::new(Expr::Ref("probe".to_string(), ModuleId::default(), sp())),
                    arms: vec![MatchArm {
                        pattern: pat,
                        guards: vec![(Vec::new(), body)],
                        span: sp(),
                    }],
                    span: sp(),
                },
                where_decls: Vec::new(),
                sig: None,
                bang: false,
                wrote_params: false,
                span: sp(),
            },
        ],
        mode: Mode::Complete,
        mode_explicit: true,
    }
}

fn infer(m: &Module) -> Result<TypedModule, crate::CompileError> {
    infer_module(m, Mode::Complete)
}

#[test]
fn unboxed_tuple_pattern_binds_components_in_inference() {
    // `use = case probe of { (# x, y #) -> x }`, `probe :: (# Int, Int #)`.
    let m = module_with_tuple_match(
        TypeExpr::TUnboxedTuple2(Box::new(int_t()), Box::new(int_t())),
        Pattern::UnboxedTuple2(
            Box::new(Pattern::Var("x".to_string())),
            Box::new(Pattern::Var("y".to_string())),
        ),
        Expr::Ref("x".to_string(), ModuleId::default(), sp()),
    );
    infer(&m).expect("an unboxed 2-tuple pattern must typecheck against an unboxed 2-tuple");
}

#[test]
fn unboxed_tuple_pattern_arity_mismatch_is_a_type_error() {
    // `use = case probe of { (# x, y #) -> x }`, `probe :: (# Int #)`.
    let m = module_with_tuple_match(
        TypeExpr::TUnboxedTuple1(Box::new(int_t())),
        Pattern::UnboxedTuple2(
            Box::new(Pattern::Var("x".to_string())),
            Box::new(Pattern::Var("y".to_string())),
        ),
        Expr::Ref("x".to_string(), ModuleId::default(), sp()),
    );
    assert!(
        infer(&m).is_err(),
        "an unboxed 2-tuple pattern must not match an unboxed 1-tuple scrutinee"
    );
}

#[test]
fn unboxed_tuple_pattern_against_lifted_scrutinee_is_a_type_error() {
    // `use = case probe of { (# x, y #) -> x }`, `probe :: Int`.
    let m = module_with_tuple_match(
        int_t(),
        Pattern::UnboxedTuple2(
            Box::new(Pattern::Var("x".to_string())),
            Box::new(Pattern::Var("y".to_string())),
        ),
        Expr::Ref("x".to_string(), ModuleId::default(), sp()),
    );
    assert!(
        infer(&m).is_err(),
        "an unboxed tuple pattern must not match a lifted scrutinee"
    );
}

#[test]
fn component_pattern_is_checked_against_the_component_type() {
    // `use = case probe of { (# x, 0 #) -> x }`, `probe :: (# Int, Bool #)`:
    // the literal pattern in the second component must fail against `Bool`.
    let m = module_with_tuple_match(
        TypeExpr::TUnboxedTuple2(Box::new(int_t()), Box::new(TypeExpr::TName("Bool".into()))),
        Pattern::UnboxedTuple2(
            Box::new(Pattern::Var("x".to_string())),
            Box::new(Pattern::NumericLit(crate::ast::NumericLit::Integer(
                crate::ast::IntLit::Small(0),
            ))),
        ),
        Expr::Ref("x".to_string(), ModuleId::default(), sp()),
    );
    assert!(
        infer(&m).is_err(),
        "an integer pattern in the second component must be rejected against Bool"
    );
}

#[test]
fn unboxed_tuple_arm_is_total_for_a_tuple_scrutinee() {
    // Realtime mode enforces compile-time totality for scalar matches; a single
    // irrefutable unboxed-tuple arm covers every value of the tuple type.
    let mut m = module_with_tuple_match(
        TypeExpr::TUnboxedTuple2(Box::new(int_t()), Box::new(int_t())),
        Pattern::UnboxedTuple2(
            Box::new(Pattern::Var("x".to_string())),
            Box::new(Pattern::Var("y".to_string())),
        ),
        Expr::Ref("x".to_string(), ModuleId::default(), sp()),
    );
    m.mode = Mode::Realtime;
    m.mode_explicit = true;
    infer(&m).expect("an irrefutable unboxed tuple arm must be total under realtime");
}

#[test]
fn pattern_vars_walks_unboxed_tuple_patterns() {
    let p = Pattern::UnboxedTuple2(
        Box::new(Pattern::Var("a".to_string())),
        Box::new(Pattern::UnboxedTuple1(Box::new(Pattern::Var(
            "b".to_string(),
        )))),
    );
    assert_eq!(crate::reduce::pattern_vars(&p), vec!["a", "b"]);
    // And the desugarer's `bound_pattern_vars` agrees (tested through a real
    // desugar of a `PatternBinding` with an unboxed tuple pattern).
    let mut src = Module {
        module: Some("Test".to_string()),
        exports: None,
        export_members: Vec::new(),
        imports: Vec::new(),
        decls: vec![Decl::PatternBinding {
            module: ModuleId::default(),
            bindings: vec![(
                p.clone(),
                Expr::Ref("probe".to_string(), ModuleId::default(), sp()),
            )],
            span: sp(),
        }],
        mode: Mode::Complete,
        mode_explicit: true,
    };
    crate::desugar::desugar_program(&mut src, ModuleId::default())
        .expect("a pattern binding over an unboxed tuple desugars");
    let names: Vec<String> = src
        .decls
        .iter()
        .filter_map(|d| match d {
            Decl::Eval { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert!(
        names.contains(&"a".to_string()) && names.contains(&"b".to_string()),
        "both tuple components must produce bindings, got {names:?}"
    );
}

#[test]
fn vty_to_type_expr_spells_unboxed_tuples() {
    let env = TypeEnv::with_builtins_mode(Mode::Complete);
    let int_ty = ValueTy::int_ty(&env);
    let scheme = Scheme {
        lam_count: 0,
        wrote_params: true,
        vars: Vec::new(),
        constraints: Vec::new(),
        ty: Ty::value(ValueTy::UnboxedTuple2(
            Box::new(int_ty.clone()),
            Box::new(int_ty.clone()),
        )),
        body: None,
    };
    let spelled = env
        .scheme_to_type_expr(&scheme)
        .expect("an unboxed 2-tuple value type must have a TypeExpr spelling");
    assert!(
        matches!(spelled, TypeExpr::TUnboxedTuple2(_, _)),
        "expected TUnboxedTuple2, got {spelled:?}"
    );
}

#[test]
fn st_module_imports_base_and_resolves_family_and_base_names() {
    let env = TypeEnv::with_builtins_mode(Mode::Complete);
    let st = env
        .module_named(INTERNAL_ST_MODULE)
        .expect("RLC.Internal.ST exists");
    let base = env.module_named(COMPILER_MODULE).expect("RLC.base exists");
    // `RLC.Internal.ST` imports `RLC.base`, so base names resolve in its scope.
    assert!(
        env.imports_of(st).contains(&base),
        "RLC.Internal.ST must import RLC.base"
    );
    for name in ["Tuple2", "Int", "ST", "STRef", "STArray"] {
        assert!(
            matches!(
                env.resolve(name, NameSpace::TyCon, st),
                Resolution::Declared(_)
            ),
            "`{name}` must resolve from RLC.Internal.ST"
        );
    }
    assert_eq!(env.type_ctor_arity_in("Tuple2", st), Some(2));
}

#[test]
fn compiler_declarations_validate_in_their_own_scope() {
    let env = TypeEnv::with_builtins_mode(Mode::Complete);
    let base = env.module_named(COMPILER_MODULE).expect("RLC.base exists");
    let st = env
        .module_named(INTERNAL_ST_MODULE)
        .expect("RLC.Internal.ST exists");
    let mut decls: Vec<Decl> = env
        .modules
        .get(&base)
        .map(|m| {
            m.bodies
                .iter()
                .filter(|d| matches!(d, Decl::Foreign { .. } | Decl::Data { .. }))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    assert!(!decls.is_empty(), "RLC.base declares primitives");
    env.validate_type_names(&decls, base)
        .expect("every RLC.base signature and data declaration must validate in its own scope");
    // The ST family's newtype fields must validate in RLC.Internal.ST's scope.
    for name in ["ST", "STRef", "STArray", "STBuffer"] {
        if let Some(info) = env.newtype_info(name) {
            let mut d = Decl::Newtype {
                module: st,
                name: name.to_string(),
                tyvars: info.tyvars.clone(),
                ctor: info.ctor.clone(),
                target: info.target.clone(),
                field: info.field.clone(),
                deriving: Vec::new(),
                span: sp(),
            };
            d.set_module(st);
            decls.clear();
            decls.push(d);
            env.validate_type_names(&decls, st)
                .unwrap_or_else(|e| panic!("`{name}` must validate in RLC.Internal.ST: {e}"));
        }
    }
}
