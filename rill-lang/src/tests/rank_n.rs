//! Full rank-N polymorphism: `forall` in argument/result/annotation/field
//! positions, skolem/rigid variable rules, and general subsumption replacing
//! the old ST-only rank-2 special case.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::lexer::tokenize;
use crate::mode::Mode;
use crate::parser::parse;
use crate::types::infer::{infer_module, TypedModule};
use crate::types::ty::{TypeVarId, ValueTy};

/// Infer `src` as a LIBRARY module at `Mode::Complete`, panicking on error.
fn infer_typed(src: &str) -> TypedModule {
    let full = format!("module Test where\n{src}");
    let toks = tokenize(&full).expect("lex");
    let mut prog = parse(&toks, full.as_bytes()).expect("parse");
    crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
        .expect("desugar");
    infer_module(&prog, Mode::Complete).unwrap_or_else(|e| panic!("`{src}` must typecheck: {e}"))
}

/// Infer `src` and return its error, if any.
fn infer_err(src: &str) -> Option<crate::CompileError> {
    let full = format!("module Test where\n{src}");
    let toks = tokenize(&full).expect("lex");
    let mut prog = parse(&toks, full.as_bytes()).expect("parse");
    crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
        .expect("desugar");
    infer_module(&prog, Mode::Complete).err()
}

fn infer_err_msg(src: &str) -> String {
    match infer_err(src) {
        Some(e) => e.to_string(),
        None => panic!("`{src}` must be rejected"),
    }
}

/// Whether `t` contains a `ValueTy::Forall` anywhere.
fn contains_forall(t: &ValueTy) -> bool {
    match t {
        ValueTy::Forall(_) => true,
        ValueTy::Con(_, _, args) => args.iter().any(contains_forall),
        ValueTy::Thunk(a, r) => contains_forall(a) || contains_forall(r),
        ValueTy::TyConApp(_, args) => args.iter().any(contains_forall),
        _ => false,
    }
}

/// Every `TypeVarId` bound by a `ValueTy::Forall` anywhere in `t`.
fn forall_bound_ids(t: &ValueTy) -> Vec<TypeVarId> {
    match t {
        ValueTy::Forall(p) => {
            let mut out: Vec<TypeVarId> = p.vars.iter().map(|(v, _)| *v).collect();
            out.extend(forall_bound_ids(&p.body));
            out
        }
        ValueTy::Con(_, _, args) => args.iter().flat_map(forall_bound_ids).collect(),
        ValueTy::Thunk(a, r) => {
            let mut out = forall_bound_ids(a);
            out.extend(forall_bound_ids(r));
            out
        }
        ValueTy::TyConApp(_, args) => args.iter().flat_map(forall_bound_ids).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn forall_argument_converts_to_forall() {
    let t =
        infer_typed("f :: (forall a. a -> a) -> (Int, Double);\nf g = (g 1, g 2.0);\nprobe = 0.0;");
    let scheme = &t.decl_schemes["f"];
    assert!(
        contains_forall(&scheme.ty.vty),
        "the argument's forall must be represented as a ValueTy::Forall, got {:?}",
        scheme.ty.vty
    );
}

#[test]
fn nested_forall_is_alpha_renamed() {
    let t = infer_typed("f :: forall a. (forall a. a -> a) -> a -> a;\nf g x = g x;\nprobe = 0.0;");
    let scheme = &t.decl_schemes["f"];
    let bound = forall_bound_ids(&scheme.ty.vty);
    assert!(
        bound.len() == 1,
        "one inner forall binder must be present, got bound ids {:?} in {:?}",
        bound,
        scheme.ty.vty
    );
    let inner = bound[0];
    assert!(
        !scheme.vars.contains(&inner),
        "the inner forall's binder must be distinct from the outer scheme binder (vars {:?}, inner {})",
        scheme.vars,
        inner
    );
}

#[test]
fn impredicative_list_rejected() {
    let msg = infer_err_msg("xs :: [forall a. a -> a];\nxs = [id];\nprobe = 0.0;");
    assert!(
        msg.contains("Illegal polymorphic type") && msg.contains("ImpredicativeTypes"),
        "a forall under a list constructor must be rejected with the impredicativity error, got: {msg}"
    );
}

#[test]
fn impredicative_maybe_and_tuple_fields_rejected() {
    for (why, src) in [
        (
            "tuple data field",
            "data T = T (Int, forall a. a -> a);\nprobe = 0.0;",
        ),
        (
            "Maybe signature",
            "x :: Maybe (forall a. a -> a);\nx = Just id;\nprobe = 0.0;",
        ),
    ] {
        let msg = infer_err_msg(src);
        assert!(
            msg.contains("Illegal polymorphic type") || msg.contains("ImpredicativeTypes"),
            "{why} must be rejected as impredicative, got: {msg}"
        );
    }
}

#[test]
fn impredicative_synonym_list_rejected() {
    let msg = infer_err_msg("type Id = forall a. a -> a;\nxs :: [Id];\nxs = [id];\nprobe = 0.0;");
    assert!(
        msg.contains("Illegal polymorphic type") || msg.contains("ImpredicativeTypes"),
        "a synonym expanding to a forall under a list must be rejected, got: {msg}"
    );
    assert!(
        infer_err("type Id = forall a. a -> a;\nf :: Id -> Int;\nf g = g 1;\nprobe = 0.0;")
            .is_none(),
        "a forall at a synonym root argument position must be accepted"
    );
}

#[test]
fn data_direct_forall_field_accepted() {
    assert!(
        infer_err("data T = T (forall a. a -> a);\nprobe = 0.0;").is_none(),
        "a direct positional forall data field is accepted by GHC RankNTypes"
    );
    assert!(
        infer_err("newtype N = N (forall a. a -> a);\nprobe = 0.0;").is_none(),
        "a direct forall newtype field is accepted by GHC RankNTypes"
    );
}

#[test]
fn synonym_root_signature_becomes_scheme() {
    let t = infer_typed("type Id = forall a. a -> a;\nf :: Id;\nf x = x;\nprobe = 0.0;");
    let scheme = &t.decl_schemes["f"];
    assert!(
        !scheme.vars.is_empty(),
        "a root synonym forall must become outer scheme binders, got vars {:?} ty {:?}",
        scheme.vars,
        scheme.ty.vty
    );
    assert!(
        !matches!(scheme.ty.vty, ValueTy::Forall(_)) && !contains_forall(&scheme.ty.vty),
        "the root synonym forall must not remain a ValueTy::Forall, got {:?}",
        scheme.ty.vty
    );
}

// Task 2: rigidity, levels, and subsumption at use sites.

#[test]
fn rigid_signature_variable_cannot_become_concrete() {
    for (why, src) in [
        (
            "implicit signature variable",
            "f :: a -> a;\nf x = True;\nprobe = 0.0;",
        ),
        (
            "explicit forall",
            "f :: forall a. a -> a;\nf x = True;\nprobe = 0.0;",
        ),
    ] {
        let msg = infer_err_msg(src);
        assert!(
            msg.contains("rigid type variable") && msg.contains("`a`") && msg.contains("f"),
            "{why}: `f x = True` must reject with a rigid type variable naming `a` and `f`, got: {msg}"
        );
    }
}

#[test]
fn rigid_body_num_demand_rejected() {
    for (why, src) in [
        ("operator", "f :: a -> a;\nf x = x + 1.0;\nprobe = 0.0;"),
        ("literal", "f :: a -> a;\nf x = 1;\nprobe = 0.0;"),
    ] {
        let msg = infer_err_msg(src);
        assert!(
            msg.contains("Num"),
            "{why}: a rigid body demanding Num must name the class, got: {msg}"
        );
    }
}

#[test]
fn rank2_id_lambda_and_named_myid_compile() {
    let head = "f :: (forall a. a -> a) -> (Int, Double);\nf g = (g 1, g 2.0);\n";
    for (why, tail) in [
        ("id", "probe = f id;"),
        ("lambda", "probe = f (\\x -> x);"),
        ("named myid", "myid x = x;\nprobe = f myid;"),
    ] {
        assert!(
            infer_err(&format!("{head}{tail}")).is_none(),
            "{why}: passing a polymorphic value to a rank-2 parameter must typecheck"
        );
    }
}

#[test]
fn rank2_lambda_with_num_rejected() {
    let msg = infer_err_msg(
        "f :: (forall a. a -> a) -> (Int, Double);\nf g = (g 1, g 2.0);\nprobe = f (\\x -> x + 1);",
    );
    assert!(
        msg.contains("Num") && msg.contains("forall"),
        "the rank-2 argument's Num demand must be rejected naming Num and the forall, got: {msg}"
    );
}

#[test]
fn rank_mismatch_both_directions() {
    let a = "f :: (forall a. a -> a) -> Int;\nf g = g 1;\n";
    let b = "h :: (Int -> Int) -> Int;\nh g = g 1;\n";
    let m1 = infer_err_msg(&format!("{a}{b}probe = h f;"));
    assert!(
        m1.contains("forall") && m1.contains("Int"),
        "passing a rank-2 function to a monomorphic parameter must reject, got: {m1}"
    );
    let m2 = infer_err_msg(&format!("{a}{b}probe = f h;"));
    assert!(
        m2.contains("rigid") && m2.contains("Int"),
        "passing a monomorphic function to a rank-2 parameter must reject naming the rigid variable, got: {m2}"
    );
}

#[test]
fn result_position_forall_instantiates_per_use() {
    for (why, body) in [("id", "f n = id"), ("lambda", "f n x = x")] {
        let src = format!("f :: Int -> forall a. a -> a;\n{body};\nprobe = (f 1 2, f 1 2.0);");
        assert!(
            infer_err(&src).is_none(),
            "{why}: a result-position forall must instantiate at each use"
        );
    }
}

#[test]
fn expression_annotation_forall() {
    assert!(
        infer_err("probe = ((id :: forall a. a -> a) 1, (id :: forall a. a -> a) 2.0);").is_none(),
        "an annotated polymorphic id must instantiate at each use"
    );
    assert!(
        infer_err("probe = ((\\x -> x) :: forall a. a -> a) 1;").is_none(),
        "an annotated polymorphic lambda must be accepted"
    );
}

#[test]
fn data_and_newtype_forall_fields() {
    assert!(
        infer_err("data T = T (forall a. a -> a);\ng (T k) = (k 1, k 2.0);\nprobe = g (T id);")
            .is_none(),
        "a positional forall data field must be constructed, matched and applied at two types"
    );
    assert!(
        infer_err(
            "newtype N = N (forall a. a -> a);\nunN (N g) = g;\nprobe = (unN (N id) 1, unN (N id) 2.0);"
        )
        .is_none(),
        "a forall newtype field must be constructed, matched and applied at two types"
    );
}

#[test]
fn constrained_rank2_eq_lambda_accepts_and_num_rejects() {
    let head = "f :: (forall a. Eq a => a -> Bool) -> (Bool, Bool);\nf g = (g (1::Int), g (1.0::Double));\n";
    assert!(
        infer_err(&format!("{head}probe = f (\\x -> x == x);")).is_none(),
        "an Eq-constrained rank-2 lambda must be accepted"
    );
    let msg = infer_err_msg(&format!("{head}probe = f (\\x -> x == 1);"));
    assert!(
        msg.contains("Num") && msg.contains("Eq"),
        "`\\x -> x == 1` at a forall a. Eq a => parameter must reject naming Num and Eq, got: {msg}"
    );
}

#[test]
fn constrained_forall_directional_entailment() {
    // GHC 9.10.3: the expected forall's constraints are GIVENS; the actual
    // forall's constraints must be entailed by them. `Ord` entails `Eq`, so an
    // `Eq`-constrained actual satisfies an `Ord`-constrained expected, while an
    // `Ord`-constrained actual does not satisfy an `Eq`-constrained expected.
    let h = "h :: forall a. Eq a => a -> Bool;\nh x = x == x;\n";
    let f = "f :: (forall a. Ord a => a -> Bool) -> (Bool, Bool);\nf g = (g (1::Int), g (1.0::Double));\n";
    assert!(
        infer_err(&format!("{h}{f}probe = f h;")).is_none(),
        "Eq-constrained actual must subsume into Ord-constrained expected (Ord entails Eq)"
    );
    let rev = "h :: forall a. Ord a => a -> Bool;\nh x = x <= x;\nf :: (forall a. Eq a => a -> Bool) -> (Bool, Bool);\nf g = (g (1::Int), g (1.0::Double));\nprobe = f h;";
    let msg = infer_err_msg(rev);
    assert!(
        msg.contains("Ord"),
        "Ord-constrained actual must not subsume into Eq-constrained expected, got: {msg}"
    );
}

#[test]
fn constrained_lambda_at_num_forall() {
    assert!(
        infer_err(
            "f :: (forall a. Num a => a -> a) -> (Int, Double);\nf g = (g 1, g 1.5);\nprobe = f (\\x -> x + 1);"
        )
        .is_none(),
        "a Num-constrained lambda at a rank-2 Num parameter must be accepted"
    );
}

// Task 3: runST/runSTArray through the general signature path.

/// Compile `src` and evaluate `probe` in `Mode::Complete`, returning the error
/// or the materialized result's `Double` when it is one.
fn eval_probe_double(src: &str) -> Result<Option<f64>, crate::CompileError> {
    use crate::ffi::ForeignRegistry;
    let (decls, expr) = src.rsplit_once("probe = ").expect("source must bind probe");
    let expr = expr.trim().trim_end_matches(';');
    let decls = if decls.trim_start().starts_with("{-#") {
        decls.to_string()
    } else {
        format!("{{-# MODE complete #-}}\n{decls}")
    };
    let ir = crate::compile_eval::<f32, 256>(&decls, expr, Mode::Complete)?;
    let mut world = crate::vm::Vm::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(ForeignRegistry::new()),
        params: rill_core::Params::new(common::RATE),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut world)?;
    let v = world.result().expect("the run must produce a result");
    let value = world.arena().get(v).cloned().expect("result ref resolves");
    Ok(common::un_double(&world, &value))
}

fn eval_err_msg(src: &str) -> String {
    match eval_probe_double(src) {
        Ok(_) => panic!("`{src}` must be rejected"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn runst_ok_through_general_path() {
    let got = eval_probe_double(
        "probe = runST (do { r <- newSTRef 1.0; writeSTRef r 42.0; readSTRef r });",
    )
    .unwrap_or_else(|e| panic!("runST must typecheck through the general path: {e}"));
    assert_eq!(got, Some(42.0));
}

#[test]
fn runst_non_st_rejected_general() {
    let msg = eval_err_msg("probe = runST (1.0 :: Double);");
    assert!(
        msg.contains("cannot unify") && msg.contains("Double") && msg.contains("ST"),
        "expected an ordinary ST-vs-Double mismatch, got: {msg}"
    );
}

#[test]
fn runst_lambda_rejected_general() {
    let msg = eval_err_msg("probe = runST (\\s -> 1.0);");
    assert!(
        msg.contains("cannot unify") && msg.contains("ST"),
        "expected an ordinary arrow-vs-ST mismatch, got: {msg}"
    );
    assert!(
        !msg.contains("takes the `ST s a` computation directly"),
        "no ST-specific wording may remain, got: {msg}"
    );
}

#[test]
fn runst_escape_rejected_general() {
    let msg = eval_err_msg("probe = runST (do { r <- newSTRef 0.0; return r });");
    assert!(
        msg.contains("rigid") && msg.contains("`s`") && msg.contains("STRef"),
        "expected the general rigid-variable escape diagnostic naming s and STRef, got: {msg}"
    );
}

#[test]
fn runst_nested_region_rejected_general() {
    let msg = eval_err_msg(
        "probe = runST (do { r <- newSTRef 1.0; c <- newSTRef (runST (writeSTRef r 99.0)); v <- readSTRef r; return v });",
    );
    assert!(
        msg.contains("rigid") && msg.contains("`s`"),
        "expected a general rigid-variable diagnostic naming s, got: {msg}"
    );
    assert!(
        !msg.contains("ENCLOSING"),
        "the ST-specific nested-region wording must be gone, got: {msg}"
    );
}

#[test]
fn runst_nested_independent_regions_ok() {
    let got = eval_probe_double(
        "probe = runST (do { a <- newSTRef 1.0; let { i = runST (do { b <- newSTRef 2.0; readSTRef b }) }; readSTRef a });",
    )
    .unwrap_or_else(|e| panic!("nested independent regions must typecheck: {e}"));
    assert_eq!(got, Some(1.0));
}

#[test]
fn runst_esc_param_accepted() {
    // `esc :: ST s Int` is a polymorphic ST computation whose region variable
    // is the SAME outer variable; instantiating `runST`'s `forall s.` at the
    // call site creates a meta inside the scope, so `runST esc` is accepted.
    assert!(
        infer_err(
            "esc :: ST s Int;\nesc = do { r <- newSTRef 1; readSTRef r };\nprobe = runST esc;"
        )
        .is_none(),
        "runST applied to a definition of type ST s Int must typecheck"
    );
}

#[test]
fn runst_array_non_starray_rejected_general() {
    let msg = eval_err_msg("probe = runSTArray (do { return 1.0 });");
    assert!(
        msg.contains("STArray") && (msg.contains("cannot unify") || msg.contains("no instance")),
        "expected an ordinary mismatch naming STArray, got: {msg}"
    );
    assert!(
        !msg.contains("runSTArray body must produce"),
        "the ST-specific runSTArray wording must be gone, got: {msg}"
    );
}
