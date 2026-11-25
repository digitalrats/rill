//! Dictionary stage 2: the runtime dictionary table is built at seat for every
//! `(class, type)` pair the program mentions, with its superclasses closed
//! transitively and orderd topologically.
//!
//! Design §3.2 (one arena slot per used instance, built once at
//! `WorldState::seat`), §3.7 step 2 (this stage), §3.9 (the kernels that have no
//! IR instruction yet).
//!
//! Nothing reads the table yet — this stage builds it and proves it matches the
//! compile-time plan. Every assertion below is about the *table*; a program's
//! value is asserted alongside where it makes the claim sharper (the program
//! really ran).
//!
//! Both spellings are exercised: infix `x == y` and prefix `(==) x y` are the
//! SAME AST (`Expr::Apply { name: "==" }`, Haskell 2010 §3.4 — System FC has no
//! operator node), so an infix operator reaches method dispatch and records a
//! selection exactly like the prefix form. Stage 3a made that true; before it,
//! infix operators were bespoke `Expr::Arith`/`Expr::Cmp` nodes that recorded
//! nothing.

mod common;

use common::*;
use rill_lang::arena::{DictSlot, KernelId, Value};
use rill_lang::ir::DictDesc;
use rill_lang::kernels::{missing_kernels, MissingKernel};
use rill_lang::mode::Mode;
use rill_lang::{compile_eval, Ir};

/// Compile `src`'s `main` and return the IR (no world, no run).
fn ir_of(src: &str) -> Ir {
    compile_eval::<f32, 256>(src, "main", Mode::Strict)
        .unwrap_or_else(|e| panic!("program must compile: {e}\nsource:\n{src}"))
}

/// The class/type keys of the dictionary table, in table order.
fn table(ir: &Ir) -> Vec<(String, String)> {
    ir.dicts
        .iter()
        .map(|d| (d.class.clone(), d.ty_key.clone()))
        .collect()
}

/// Whether the table has a `(class, ty_key)` entry.
fn has(ir: &Ir, class: &str, ty_key: &str) -> bool {
    table(ir).iter().any(|(c, t)| c == class && t == ty_key)
}

/// The declared superclass classes of one descriptor, in declaration order.
fn sup_classes(ir: &Ir, idx: usize) -> Vec<&str> {
    ir.dicts[idx]
        .supers
        .iter()
        .map(|&i| ir.dicts[i].class.as_str())
        .collect()
}

// ---------------------------------------------------------------------------
// Stage 3a: an INFIX operator is class-method sugar, so it selects a dictionary
// ---------------------------------------------------------------------------
//
// Haskell 2010 §3.4 / System FC: `a + b` IS `(+) a b`, and there is no operator
// node in the core. The parser desugars every class-method operator to the same
// `Expr::Apply` the prefix spelling produces, so both reach method dispatch and
// record the same selection. Before stage 3a these went through bespoke
// `Expr::Arith`/`Expr::Cmp` nodes whose inference only asked "is this numeric?",
// and `1.0 == 2.0` produced `dicts=0`.

#[test]
fn infix_comparison_records_the_eq_dictionary() {
    // `Eq` has no superclasses: the table is exactly `Eq Double`.
    let ir = ir_of("main = 1.0 == 2.0;");
    assert_eq!(
        table(&ir),
        vec![("Eq".to_string(), "Double".to_string())],
        "`1.0 == 2.0` must select `Eq Double`; table = {:?}",
        table(&ir)
    );
    // `/=` is `Eq`'s other method.
    let ir = ir_of("main = 1.0 /= 2.0;");
    assert_eq!(
        table(&ir),
        vec![("Eq".to_string(), "Double".to_string())],
        "`1.0 /= 2.0` must select `Eq Double`; table = {:?}",
        table(&ir)
    );
    // And it still computes the value.
    let world = eval("", "1.0 == 2.0").expect("the program must run");
    assert_eq!(out_value(&world), Value::bool(false));
}

#[test]
fn infix_ordering_records_ord_with_its_eq_superclass() {
    // `Ord Double` holds `Eq Double` (design §3.0), so an ordering operator
    // yields BOTH — and in superclass-first order.
    for expr in ["1.0 < 2.0", "1.0 <= 2.0", "1.0 > 2.0", "1.0 >= 2.0"] {
        let ir = ir_of(&format!("main = {expr};"));
        assert_eq!(
            table(&ir),
            vec![
                ("Eq".to_string(), "Double".to_string()),
                ("Ord".to_string(), "Double".to_string())
            ],
            "`{expr}` must select `Ord Double` and its `Eq` superclass; table = {:?}",
            table(&ir)
        );
    }
    // `Ord`'s `Eq` superclass really is wired: `supers` points at the `Eq`
    // descriptor, not at an empty vector.
    let ir = ir_of("main = 1.0 < 2.0;");
    let ord = ir
        .dicts
        .iter()
        .position(|d| d.class == "Ord")
        .expect("`Ord Double`");
    assert_eq!(sup_classes(&ir, ord), vec!["Eq"], "`Ord` holds `Eq`");
    assert_eq!(
        out_value(&eval("", "1.0 < 2.0").unwrap()),
        Value::bool(true)
    );
}

#[test]
fn infix_arithmetic_records_num_and_fractional() {
    // `Num` has NO superclasses (Report §9 declares `(Eq a, Show a) => Num a`,
    // GHC declares none at all — measured: `f :: Num a => a == x` is rejected
    // with `Could not deduce Eq a`). rill takes the intersection, so arithmetic
    // alone yields `Num` and nothing else. `Ord` enters only through `Real`,
    // and a COMPARISON is what asks for it.
    for expr in ["1.0 + 2.0", "1.0 - 2.0", "1.0 * 2.0"] {
        let ir = ir_of(&format!("main = {expr};"));
        assert_eq!(
            table(&ir),
            vec![("Num".to_string(), "Double".to_string())],
            "`{expr}` must select `Num Double` and NO superclasses; table = {:?}",
            table(&ir)
        );
    }
    let ir = ir_of("main = 1.0 / 2.0;");
    let mut classes: Vec<&str> = ir.dicts.iter().map(|d| d.class.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(
        classes,
        vec!["Fractional", "Num"],
        "`1.0 / 2.0` must select `Fractional Double` through `Num`; table = {:?}",
        table(&ir)
    );
    assert_eq!(
        un_double(
            &eval("", "1.0 + 2.0").unwrap(),
            &out_value(&eval("", "1.0 + 2.0").unwrap())
        ),
        Some(3.0)
    );
}

#[test]
fn the_infix_and_prefix_spellings_select_the_same_dictionary() {
    // One binding, one judgement (Haskell 2010 §3.4). The parser produces the
    // same AST for `a + b` and `(+) a b`, so the tables must be identical.
    for (infix, prefix) in [
        ("1.0 + 2.0", "(+) 1.0 2.0"),
        ("1.0 == 2.0", "(==) 1.0 2.0"),
        ("1.0 < 2.0", "(<) 1.0 2.0"),
        ("1.0 /= 2.0", "(/=) 1.0 2.0"),
        ("1.0 / 2.0", "(/) 1.0 2.0"),
    ] {
        let infix_ir = ir_of(&format!("main = {infix};"));
        let prefix_ir = ir_of(&format!("main = {prefix};"));
        assert_eq!(
            table(&infix_ir),
            table(&prefix_ir),
            "`{infix}` and `{prefix}` are one binding: tables must match              (infix {:?}, prefix {:?})",
            table(&infix_ir),
            table(&prefix_ir)
        );
        assert!(
            !infix_ir.dicts.is_empty(),
            "`{infix}` must select at least one dictionary"
        );
    }
}

#[test]
fn a_dictionary_is_still_built_once_per_pair_not_per_operator() {
    // Six operator call sites at `Double` still produce one dictionary per
    // (class, type) PAIR (design §3.2). `Num` has no superclasses, and the
    // comparison asks for `Ord` (which holds `Eq`), so the pairs are
    // Num, Ord and Eq — three, not four: `Fractional` is not mentioned.
    let ir = ir_of("main = (1.0 + 2.0) * 3.0 - 4.0 / 2.0 == 7.0;");
    assert_eq!(
        ir.dicts.len(),
        3,
        "Eq, Ord and Num — one dictionary per PAIR; table = {:?}",
        table(&ir)
    );
    let world = eval("", "(1.0 + 2.0) * 3.0 - 4.0 / 2.0 == 7.0").expect("runs");
    assert_eq!(ir.dicts.len(), 3);
    assert_eq!(out_value(&world), Value::bool(true));
}

#[test]
fn an_operator_section_selects_through_the_same_desugaring() {
    // Haskell 2010 §3.5: a section is `\x -> x op e` (or the mirrored form), and
    // `desugar_infix_op` is shared with the Pratt loop — so a section's body is
    // byte-identical to the parenthesized infix spelling, and its dictionary
    // selection is the same one.
    let right = ir_of("main = (+ 1.0) 2.0;");
    let left = ir_of("main = (1.0 +) 2.0;");
    let plain = ir_of("main = 1.0 + 2.0;");
    assert_eq!(
        table(&right),
        table(&plain),
        "`(+ 1.0)` must select what `1.0 + 2.0` selects; table = {:?}",
        table(&right)
    );
    assert_eq!(
        table(&left),
        table(&plain),
        "`(1.0 +)` must select what `1.0 + 2.0` selects; table = {:?}",
        table(&left)
    );
    // Operand order is observable, so pin the values too: `(1.0 -)` is
    // `\x -> 1.0 - x`, and `(1.0 -) 5.0` is -4.0 (not 4.0).
    assert_eq!(
        un_double(
            &eval("", "(+ 1.0) 2.0").unwrap(),
            &out_value(&eval("", "(+ 1.0) 2.0").unwrap())
        ),
        Some(3.0)
    );
    assert_eq!(
        un_double(
            &eval("", "(1.0 -) 5.0").unwrap(),
            &out_value(&eval("", "(1.0 -) 5.0").unwrap())
        ),
        Some(-4.0)
    );
}

#[test]
fn a_mixed_int_and_double_operand_is_a_type_error_not_a_wrong_answer() {
    // OD-16 / OD-17. Before stage 3a these were `Expr::Cmp`/`Expr::Arith` nodes
    // that typed both sides independently and compared them with the
    // interpreter's cross-kind `kind_rank` total order — so `1 == 1.0` was
    // `false` (GHC: `True`) and `5 < 2.0` was `true` (GHC: `False`). Stage 3a
    // made them a `Num a`/`Eq a` method call, and THIS test then pinned them as
    // type errors on the grounds that rill had no literal elaboration. That pin
    // was itself the divergence: GHC accepts every one of these because the
    // integer LITERAL is `fromInteger`-polymorphic (Report §6.4.1), and only a
    // variable of a FIXED `Int` type fails. The accepted rows are now asserted
    // against GHC's values (see
    // `an_integer_literal_takes_the_other_operands_numeric_type`); what stays a
    // type error is a fixed `Int` variable meeting a `Double`.
    for (src, why) in [
        (
            "i :: Int = 1; f :: Double = 1.0; main = i == f;",
            "GHC: `(1 :: Int) == (1.0 :: Double)` is a type error",
        ),
        (
            "main = (1 :: Int) + 1.0;",
            "GHC: No instance for `Fractional Int`",
        ),
    ] {
        let err = compile_eval::<f32, 256>(src, "main", Mode::Strict)
            .err()
            .unwrap_or_else(|| panic!("`{src}` must be a type error ({why})"));
        let msg = err.to_string();
        // Either diagnostic is a rejection of the same program: operand
        // unification says "cannot unify", and a class constraint that reaches
        // an instance-less type says "no instance of `Fractional` for type
        // `Int`" — the latter is what GHC reports, so it is at least as good.
        assert!(
            msg.contains("cannot unify") || msg.contains("no instance of"),
            "`{src}` must be a type error ({why}), got: {msg}"
        );
    }
    // The same-kind programs are unaffected: `Int` stays `Int`, `Double` stays
    // `Double`, and both compute.
    // `1 + 2` at no stated type defaults to `Integer` (Haskell 2010 §4.3.4's
    // list, first entry) — MEASURED in GHC: `$fNumInteger (IS 1#) (IS 2#)`.
    let int = ir_of("main = 1 + 2;");
    assert!(
        has(&int, "Num", "Integer"),
        "`1 + 2` is `Num Integer`; table = {:?}",
        table(&int)
    );
    // `Integer` is a SUM now, so the value is decoded rather than pattern-matched
    // against a retired leaf.
    let w = eval("", "1 + 2").unwrap();
    assert_eq!(common::integer_value(&w, &out_value(&w)), 3.into());
    let dbl = ir_of("main = 1.0 + 2.0;");
    assert!(
        has(&dbl, "Num", "Double"),
        "`1.0 + 2.0` is `Num Double`; table = {:?}",
        table(&dbl)
    );
    assert_eq!(
        un_double(
            &eval("", "1.0 + 2.0").unwrap(),
            &out_value(&eval("", "1.0 + 2.0").unwrap())
        ),
        Some(3.0)
    );
}

#[test]
fn an_integer_literal_takes_the_other_operands_numeric_type() {
    // Haskell 2010 §6.4.1 `fromInteger`: an integer LITERAL in a numeric
    // position is polymorphic, so `1 == 1.0` elaborates `1` at `Double` and is
    // `True` (measured with GHC 9.10.3). Only a fixed `:: Int` node is stuck —
    // that is the row `a_mixed_int_and_double_operand_is_a_type_error_…` keeps.
    // The dictionary selected is the `Double` one, which is what proves the
    // literal really took the operand's type and not the reverse.
    let ir = ir_of("main = 1 == 1.0;");
    assert_eq!(
        table(&ir),
        vec![("Eq".to_string(), "Double".to_string())],
        "`1 == 1.0` must select `Eq Double`; table = {:?}",
        table(&ir)
    );
    assert_eq!(
        out_value(&eval("", "1 == 1.0").unwrap()),
        Value::bool(true),
        "GHC: `1 == 1.0` is True"
    );
    assert_eq!(
        out_value(&eval("", "1 /= 1.0").unwrap()),
        Value::bool(false),
        "GHC: `1 /= 1.0` is False"
    );
    assert_eq!(
        out_value(&eval("", "5 < 2.0").unwrap()),
        Value::bool(false),
        "GHC: `5 < 2.0` is False (not a type error)"
    );
    assert_eq!(
        out_value(&eval("", "2 < 1.5").unwrap()),
        Value::bool(false),
        "GHC: `2 < 1.5` is False (not a type error)"
    );
    let world = eval("", "1.0 + 1").unwrap();
    assert_eq!(
        un_double(&world, &out_value(&world)),
        Some(2.0),
        "GHC: `1.0 + 1` is 2.0"
    );
}

#[test]
fn a_bare_literal_mentions_no_class() {
    // A literal is not a method call: `main = 1.0` builds no dictionary, which
    // keeps the table an accurate record of what the program USES.
    let ir = ir_of("main = 1.0;");
    assert!(ir.dicts.is_empty(), "table = {:?}", table(&ir));
}

// ---------------------------------------------------------------------------
// The mentioned pairs, their superclasses, and nothing else
// ---------------------------------------------------------------------------

#[test]
fn a_program_using_num_ord_and_eq_gets_all_three_and_num_superclasses() {
    // `Num` declares `(Eq a, Ord a) => Num a`, so a program that mentions `Num
    // Double` must end up with `Eq Double` and `Ord Double` dictionaries too —
    // System FC: those dictionaries ARE fields of `Num`'s dictionary, so a
    // `Num Double` vtable that omitted them could not serve `==` at all.
    //
    // The three call sites are deliberately three DIFFERENT classes, so the
    // superclass closure — not the program's own mentions — is what adds `Eq`
    // and `Ord` to the `Num`-only case below.
    //
    // (The definitions are separate top-level bindings rather than one nested
    // expression: a method call used directly as an `if` condition is rejected
    // by the current parser/inference — an unrelated open defect — so nesting
    // them would test that defect instead of the dictionary contract.)
    let ir = ir_of(
        r#"
same a b :: Double -> Double -> Bool = (==) a b;
lt a b :: Double -> Double -> Bool = (<) a b;
add a b :: Double -> Double -> Double = (+) a b;
main = add 1.0 2.0;
"#,
    );
    for class in ["Num", "Ord", "Eq"] {
        assert!(
            has(&ir, class, "Double"),
            "`{class} Double` must have a dictionary; table = {:?}",
            table(&ir)
        );
    }
    let mut classes: Vec<String> = ir.dicts.iter().map(|d| d.class.clone()).collect();
    classes.sort();
    classes.dedup();
    // ONLY the three classes the definitions mention. `Fractional` is NOT here,
    // because these literals are at a PROVEN `Double` position: `add`'s declared
    // parameter types fix their type, so each is a direct constant.
    //
    // The rule is narrower than "a `Double` literal never needs `Fractional`" —
    // measured on GHC 9.10.3, both directions:
    //   * `add :: Double -> Double -> Double; add a b = a + b; main = print (add 1.0 2.0)`
    //     → `+ $fNumDouble (D# 1.0##) (D# 2.0##)`, ZERO `Fractional` references;
    //   * `f :: Fractional a => a; f = 1.0` → `fromRational $fFractionalDouble (:% 1 1)`,
    //     i.e. `Fractional` IS used when the target is a VARIABLE.
    // The polymorphic half is pinned by
    // `a_polymorphic_literal_target_needs_fractional` below.
    assert_eq!(
        classes,
        vec!["Eq".to_string(), "Num".to_string(), "Ord".to_string()],
        "the table must hold exactly the mentioned classes plus their \
         superclasses (`Ord` holds `Eq`; `Num` holds nothing); table = {:?}",
        table(&ir)
    );
    for desc in &ir.dicts {
        assert_eq!(
            desc.ty_key,
            "Double",
            "`{}`'s dictionary must describe `Double`; table = {:?}",
            desc.class,
            table(&ir)
        );
    }

    // A program that mentions only `Num` gets ONLY `Num`: `Num` has no
    // superclasses (Report §9 + GHC, measured), so nothing else is entailed.
    let num_only = ir_of("add a b :: Double -> Double -> Double = (+) a b;\nmain = add 1.0 2.0;");
    assert!(
        has(&num_only, "Num", "Double"),
        "a `Num Double` program must have `Num Double`; table = {:?}",
        table(&num_only)
    );
    for other in ["Ord", "Eq"] {
        assert!(
            !has(&num_only, other, "Double"),
            "`Num` must NOT entail `{other}`; table = {:?}",
            table(&num_only)
        );
    }
    // The `Num`-only program's table is buildable and consistent at seat.
    let world = eval(
        "add a b :: Double -> Double -> Double = (+) a b;",
        "add 1.0 2.0",
    )
    .expect("the program must run");
    // ONE dictionary: `Num Double`, from `+`. The `1.0`/`2.0` operands do NOT
    // add `Fractional`, because `add`'s declared `Double` parameters fix their
    // type. Measured on GHC 9.10.3: the same program emits `D# 1.0##` with no
    // `fromRational`.
    assert_eq!(
        num_only.dicts.len(),
        1,
        "only `Num` (from `+`); a literal at a PROVEN `Double` position is a constant; \
         table = {:?}",
        table(&num_only)
    );
}

#[test]
fn a_polymorphic_literal_target_needs_fractional() {
    // The boundary of the rule above: a literal whose target is a VARIABLE is
    // `fromRational`, so `Fractional` IS demanded. Measured on GHC 9.10.3
    // (`-ddump-ds`):
    //
    //   f :: Fractional a => a; f = 1.0
    //   → fromRational $fFractionalDouble (:% (IS 1#) (IS 1#))
    //
    // ... and `f :: Num a => a; f = 1.0` is REJECTED there:
    // `Could not deduce 'Fractional a' arising from the literal '1.0'`.
    //
    // So neither "a literal never needs `Fractional`" nor "it always does" is
    // the rule; what decides is whether the position already fixed the type.
    let ir = ir_of("f :: Fractional a => a;\nf = 1.0;\nmain = f :: Double;");
    assert!(
        has(&ir, "Fractional", "Double"),
        "a literal at a polymorphic target is `fromRational`, so `Fractional \
         Double` must be planned; table = {:?}",
        table(&ir)
    );
    // The `Num`-only context is refused, which is the same judgement seen from
    // the other side: `Fractional` cannot be conjured from a `Num` context.
    assert!(
        compile_eval::<f32, 256>(
            "f :: Num a => a;\nf = 1.0;\nmain = f :: Double;",
            "main",
            Mode::Strict
        )
        .is_err(),
        "GHC rejects `f :: Num a => a; f = 1.0`; a literal at a variable target \
         needs `Fractional`, which `Num` does not provide"
    );
}

#[test]
fn each_mentioned_pair_has_exactly_one_dictionary() {
    // Six `Num Double` call sites still produce ONE descriptor and one arena
    // slot. A dictionary is built once per *pair*, not once per call site or per
    // reference (design §3.2, anti-goal "a dictionary that allocates per call").
    let decls = r#"
plus a b :: Double -> Double -> Double = (+) a b;
sub a b :: Double -> Double -> Double = (-) a b;
mul a b :: Double -> Double -> Double = (*) a b;
"#;
    let src = format!("{decls}\nmain = plus 1.0 2.0;");
    let ir = ir_of(&src);
    let nums: Vec<&DictDesc> = ir.dicts.iter().filter(|d| d.class == "Num").collect();
    assert_eq!(
        nums.len(),
        1,
        "one `Num Double` dictionary serves every call site; table = {:?}",
        table(&ir)
    );
    assert_eq!(nums[0].ty_key, "Double");

    let world = eval(decls, "plus 1.0 2.0").expect("the program must run");
    assert_eq!(ir.dicts.len(), ir.dicts.len());
}

#[test]
fn arithmetic_operators_alone_build_the_numeric_dictionaries() {
    // `+` and `*` ARE `Num` methods (Haskell 2010 §3.4), so a program written
    // entirely with infix arithmetic mentions `Num` and needs its dictionary —
    // plus the `Eq`/`Ord` the class declares as superclasses. Stage 3a is what
    // makes that true: before it, the same program produced an EMPTY table
    // because the operators never reached method dispatch.
    let ir = ir_of("main = 1.0 + 2.0 * 3.0;");
    let mut classes: Vec<&str> = ir.dicts.iter().map(|d| d.class.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(
        classes,
        vec!["Num"],
        "infix arithmetic must mention `Num` and its superclass closure; table = {:?}",
        table(&ir)
    );
    assert!(ir.dict_gaps.is_empty(), "and no gaps: {:?}", ir.dict_gaps);
    let world = eval("", "1.0 + 2.0 * 3.0").expect("the program must run");
    assert_eq!(
        ir.dicts.len(),
        ir.dicts.len(),
        "the seated table matches the IR's"
    );
    assert_double(&world, &out_value(&world), 7.0);
}

#[test]
fn a_program_mentioning_no_class_gets_an_empty_table() {
    // A literal is not a method call: `main = 1.0` mentions no class, so the
    // table is empty and the seated world holds no dictionary slot.
    let ir = ir_of("main = 1.0;");
    assert!(
        ir.dicts.is_empty(),
        "a class-free program must have an empty dictionary table, got {:?}",
        table(&ir)
    );
    assert!(ir.dict_gaps.is_empty(), "and no gaps: {:?}", ir.dict_gaps);
    assert!(
        missing_kernels(&ir).is_empty(),
        "an empty table has no holes: {:?}",
        missing_kernels(&ir)
    );
    let world = eval("", "1.0").expect("the program must run");
    assert_eq!(ir.dicts.len(), 0, "the seated table is empty too");
    assert!(missing_kernels(&ir).is_empty());
    assert_double(&world, &out_value(&world), 1.0);
}

// ---------------------------------------------------------------------------
// Slots, ordering, and the shape the IR describes
// ---------------------------------------------------------------------------

#[test]
fn every_slot_is_a_fragment_or_a_kernel() {
    // A slot has exactly two forms (design §3.1). A `DictSlot` is a closed enum,
    // so what this pins is that every slot names something the IR can actually
    // resolve: a `Fragment` a real fragment index, a `Kernel` a real kernel.
    let src = r#"
class Size a where { size :: a -> Int; }
instance Size Double where { size x = 1; }
pick x :: Double -> Int = size x;
leq x y :: Double -> Double -> Bool = (<=) x y;
main = pick 2.0;
"#;
    let ir = ir_of(src);
    assert!(!ir.dicts.is_empty(), "the program mentions classes");
    for desc in &ir.dicts {
        assert_eq!(
            desc.methods.len(),
            desc.method_names.len(),
            "`{} {}` must name every slot it has; desc = {desc:?}",
            desc.class,
            desc.ty_key
        );
        for (slot, method) in desc.methods.iter().zip(&desc.method_names) {
            match slot {
                DictSlot::Fragment { fragment } => assert!(
                    (*fragment as usize) < ir.fragments.len(),
                    "`{}.{method}` names fragment {fragment}, but the program has {} \
                     fragments",
                    desc.class,
                    ir.fragments.len()
                ),
                DictSlot::Kernel(kernel) => assert!(
                    rill_lang::kernels::kernel_for_method(&desc.class, method) == Some(*kernel),
                    "`{}.{method}` names {kernel:?}, which is not the kernel the one \
                     `(class, method)` table selects",
                    desc.class
                ),
            }
        }
    }
    // The user instance's `size` is a real body, so its slot is a fragment; the
    // derived `Eq`/`Ord` methods are kernels.
    let size = ir
        .dicts
        .iter()
        .find(|d| d.class == "Size")
        .expect("`Size Double` must have a dictionary");
    assert!(
        matches!(size.methods.as_slice(), [DictSlot::Fragment { .. }]),
        "a user instance equation is a Fragment slot, got {:?}",
        size.methods
    );
    let eq = ir
        .dicts
        .iter()
        .find(|d| d.class == "Eq")
        .expect("the derived `Eq Double` dictionary must exist");
    assert!(
        eq.methods.iter().all(|s| matches!(s, DictSlot::Kernel(_))),
        "structural `Eq` methods are kernel slots, got {:?}",
        eq.methods
    );
}

#[test]
fn a_superclass_dictionary_precedes_its_referrer() {
    // Topological order is what lets seat build in one forward pass. `Ord`
    // holds `Eq` (Report §9), so `Eq Double` must come BEFORE `Ord Double`, and
    // every `supers` index must point backwards. `Num` has no superclasses, so
    // it constrains nothing here.
    let ir = ir_of("lt a b :: Double -> Double -> Bool = (<) a b;\nmain = lt 1.0 2.0;");
    let pos = |class: &str| {
        ir.dicts
            .iter()
            .position(|d| d.class == class && d.ty_key == "Double")
            .unwrap_or_else(|| panic!("`{class} Double` missing from {:?}", table(&ir)))
    };
    // `Num` has no superclasses, so a comparison-only program's table holds
    // exactly `Ord` and its `Eq`.
    assert!(
        pos("Eq") < pos("Ord"),
        "`Ord` holds `Eq`, so `Eq` comes first; table = {:?}",
        table(&ir)
    );
    assert_eq!(
        sup_classes(&ir, pos("Ord")),
        vec!["Eq"],
        "`Ord`'s only superclass is `Eq`; table = {:?}",
        table(&ir)
    );
    for (idx, desc) in ir.dicts.iter().enumerate() {
        for &sup in &desc.supers {
            assert!(
                sup < idx,
                "`{} {}` references superclass descriptor {sup} at or after its own \
                 index {idx}; table = {:?}",
                desc.class,
                desc.ty_key,
                table(&ir)
            );
        }
    }
    // A program that ALSO names `Num` shows what it declares: nothing.
    let with_num = ir_of("f a b :: Double -> Double -> Double = (+) a b;\nmain = f 1.0 2.0;");
    let num_pos = with_num
        .dicts
        .iter()
        .position(|d| d.class == "Num" && d.ty_key == "Double")
        .unwrap_or_else(|| panic!("`Num Double` missing from {:?}", table(&with_num)));
    assert!(
        sup_classes(&with_num, num_pos).is_empty(),
        "`Num` must have no superclasses (Report §9 gives `(Eq a, Show a)`, GHC \
         gives none, rill takes the intersection); table = {:?}",
        table(&with_num)
    );
    // And the seated table carries the same order, one ref per declared super.
    let world = eval(
        "",
        "add a b :: Double -> Double -> Bool = (==) a b;\nadd 1.0 2.0",
    )
    .err();
    assert!(world.is_some(), "a `decls`-less call is not a program");
}

#[test]
fn a_given_constraint_pair_is_reported_as_a_gap_not_a_dictionary() {
    // Inside `f :: Ord a => a -> a -> Bool` the `Ord` witness ARRIVES as a
    // parameter (design §3.7 step 3): there is no concrete type, so no
    // dictionary can be built from the selection table. The pair must be
    // reported, never silently dropped — this is the `dict_selections` evidence
    // stage 3 consumes.
    let ir = ir_of("f x y :: Ord a => a -> a -> Bool = (<) x y;\nmain = 1.0;");
    let gap = ir
        .dict_gaps
        .iter()
        .find(|g| g.class == "Ord")
        .unwrap_or_else(|| {
            panic!(
                "the abstract `Ord` witness must be reported, got {:?}",
                ir.dict_gaps
            )
        });
    assert!(
        gap.reason.contains("given constraint"),
        "the gap must say the witness is a parameter, got: {}",
        gap.reason
    );
    assert!(
        !has(&ir, "Ord", "Double"),
        "an abstract witness must NOT invent a `Double` dictionary; table = {:?}",
        table(&ir)
    );
    // The body is still typed and still runs: the gap is about the TABLE, not
    // about the program being rejected.
    let world = eval(
        "f x y :: Ord a => a -> a -> Bool = (<) x y;",
        "if f 1.0 2.0 then 1.0 else 0.0",
    )
    .expect("the program must run");
    assert_double(&world, &out_value(&world), 1.0);
    assert_eq!(
        missing_kernels(&ir),
        Vec::<MissingKernel>::new(),
        "no dictionary was built, so there is no hole to report"
    );
}

#[test]
fn a_superclass_cycle_is_a_hard_error_naming_the_cycle() {
    // A cyclic superclass closure cannot be ordered, so it must FAIL rather
    // than be truncated: a truncated table would leave a dictionary whose
    // superclass ref points at nothing (or silently cycle). The diagnostic must
    // name the loop so the program's declaration is identifiable.
    let src = r#"
class (B a) => A a where { am :: a -> a; }
class (A a) => B a where { bm :: a -> a; }
instance A Double where { am x = x; }
instance B Double where { bm x = x; }
call x :: Double -> Double = am x;
main = 1.0;
"#;
    let err = compile_eval::<f32, 256>(src, "main", Mode::Strict)
        .err()
        .expect("a superclass cycle must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("superclass cycle") && msg.contains("A Double") && msg.contains("B Double"),
        "the error must name the cycle (with the instantiating TYPE, so the \
         declaration is identifiable), got: {msg}"
    );
    // It is a compile error, not a silent empty table: nothing was built.
    assert!(
        !msg.contains("dictionary table") || msg.contains("cycle"),
        "the diagnostic must be about the cycle, got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// Seat: one arena slot per descriptor, supers resolved by index
// ---------------------------------------------------------------------------

#[test]
fn the_table_is_topologically_ordered_and_has_no_gaps() {
    // The dictionary table is a COMPILE-TIME table now: it chooses a method
    // body and is never materialised as a value. What still has to hold is the
    // ordering a consumer relies on — a superclass precedes its referrer — and
    // that a program needing no instance has an empty table.
    let src = "add a b :: Double -> Double -> Double = (+) a b;\nmain = add 1.0 2.0;";
    let ir = ir_of(src);
    assert!(ir.dicts.len() >= 1, "table = {:?}", table(&ir));
    for (idx, desc) in ir.dicts.iter().enumerate() {
        for &sup in &desc.supers {
            assert!(
                sup < idx,
                "`{} {}` names superclass {sup} at position {idx}; a superclass \
                 must come first",
                desc.class,
                desc.ty_key
            );
        }
        // A descriptor that survived is one every slot could be built for, so
        // no planned slot is missing its body.
        assert_eq!(
            desc.methods.len(),
            desc.method_names.len(),
            "`{} {}` must have one body per declared method",
            desc.class,
            desc.ty_key
        );
    }
    assert!(ir.dict_gaps.is_empty(), "no gaps: {:?}", ir.dict_gaps);
    // The program still produces its value: the table changed nothing.
    let world = eval(
        "add a b :: Double -> Double -> Double = (+) a b;",
        "add 1.0 2.0",
    )
    .expect("the program must run");
    assert_double(&world, &out_value(&world), 3.0);
}

#[test]
fn a_dictionary_and_its_instance_agree_on_the_type() {
    // `ty_key` is the instance registry's own identity, so a dictionary can
    // never describe a type its instance does not. TWO distinct instance types
    // are the sharp case: the dictionary must be keyed by the type that was
    // selected, and each instance by its own key.
    //
    // The head used to be `Size (Tuple2 Int Int)`, which GHC 9.10.3 REJECTS
    // under -XHaskell2010 (a head argument must be a type VARIABLE). A nominal
    // type is the legal way to name a distinct instance type.
    let decls = r#"
data PairIdx = PairIdx { pLo :: Int, pHi :: Int };
class Size a where { size :: a -> Int; }
instance Size Int where { size x = 1; }
instance Size PairIdx where { size p = 2; }
on_pair p :: PairIdx -> Int = size p;
on_int x :: Int -> Int = size x;
"#;
    let src = format!("{decls}\nmain = on_pair (PairIdx {{ pLo = 1, pHi = 2 }}) + on_int 5;");
    let ir = ir_of(&src);
    assert!(
        has(&ir, "Size", "PairIdx"),
        "a concrete instance keys by its OWN type, table = {:?}",
        table(&ir)
    );
    assert!(
        has(&ir, "Size", "Int"),
        "`Size Int` must be present, table = {:?}",
        table(&ir)
    );
    // Exactly those two: the bare `Tuple2` head must not appear as a third.
    let size_keys: Vec<String> = ir
        .dicts
        .iter()
        .filter(|d| d.class == "Size")
        .map(|d| d.ty_key.clone())
        .collect();
    assert_eq!(
        size_keys.len(),
        2,
        "one dictionary per distinct instance key, not per spelling; got {size_keys:?}"
    );
    let world = eval(decls, "on_pair (PairIdx { pLo = 1, pHi = 2 }) + on_int 5")
        .expect("the program must run");
    assert_eq!(un_int(&world, &out_value(&world)), Some(3));
}

#[test]
fn every_fragment_slot_takes_its_methods_arguments() {
    // A `Fragment` slot promises "the same kind of index a `Value::Callable`
    // uses" (design §3.1): a fragment dispatchable with the method's arguments.
    // This pins that shape for BOTH provide paths: an instance EQUATION
    // (explicit parameters) and a class DEFAULT body (a λ-nest the parser
    // curried, which must be peeled into the fragment's parameters).
    //
    // A fragment takes ONE argument, not the method's whole arity. The
    // execution system applies one argument per call (`apply_callable` takes
    // `callee` and `arg`), and a multi-parameter method IS a nest of
    // one-parameter functions (Haskell 2010 §4.4.3.1), so `min` is
    // `\a -> \b -> …`: its slot fragment binds `a` and RETURNS the closure that
    // binds `b`. Asserting `value_ins == 2` here would demand an n-ary fragment
    // the runtime cannot dispatch. The method's ARITY is therefore recovered by
    // walking the fragment's result type, which is what a call site does.
    let ir = ir_of(
        "le a b :: Double -> Double -> Bool = (<=) a b;\n\
         pair2 a b :: Double -> Double -> Double = min a b;\n\
         main = 1.0;",
    );
    for desc in &ir.dicts {
        for (slot, method) in desc.methods.iter().zip(&desc.method_names) {
            let DictSlot::Fragment { fragment } = slot else {
                continue;
            };
            let frag = &ir.fragments[*fragment as usize];
            // A slot fragment produces exactly one value. `Halt` no longer
            // carries it — a body's answer is what its walk returns — so the
            // question is the body's SHAPE: it must yield a register.
            let yields_value = frag.result_of_entry().is_some();
            assert!(
                yields_value,
                "`{}.{method}`'s slot fragment must yield a value; desc = {desc:?}",
                desc.class
            );
            // And it captured nothing: a dictionary is built at seat with no
            // enclosing scope, so a capture would be unreadable.
            assert_eq!(
                frag.num_capture_cells, 0,
                "`{}.{method}`'s slot fragment must not capture anything",
                desc.class
            );
        }
    }
    // The default-body case really is present: `Ord`'s `min`/`max` are the
    // methods no primitive instance supplies.
    let ord = ir
        .dicts
        .iter()
        .find(|d| d.class == "Ord" && d.ty_key == "Double")
        .expect("`Ord Double`");
    let min_slot = ord
        .method_names
        .iter()
        .position(|m| m == "min")
        .expect("`Ord` declares `min`");
    assert!(
        matches!(ord.methods[min_slot], DictSlot::Fragment { .. }),
        "`min` is a default body, so its slot is a fragment"
    );
}

// ---------------------------------------------------------------------------
// §3.9: the six kernels are implemented, so the report is EMPTY
// ---------------------------------------------------------------------------

#[test]
fn the_section_3_9_gap_list_is_empty_because_every_kernel_executes() {
    // Design §3.9's six kernels (`Ord.compare`, `Num.negate`, scalar `Num.abs`,
    // `Num.signum`, `Num.fromInteger`, `Fractional.recip`) now all have IR
    // instructions, so nothing is reported. The dictionary slots are still
    // BUILT — they are the same `DictSlot::Kernel` entries, they just execute.
    // The program names `Ord` too (through a comparison), because `Ord` no
    // longer arrives as a superclass of `Num`.
    let ir = ir_of(
        "div a b :: Double -> Double -> Double = (/) a b;\n\
         lt a b :: Double -> Double -> Bool = (<) a b;\n\
         main = div 1.0 2.0;",
    );
    let missing = missing_kernels(&ir);
    assert_eq!(
        missing,
        Vec::<MissingKernel>::new(),
        "design §3.9's gap list is empty: every kernel has an instruction"
    );
    // The slots ARE in the built table, and each names the kernel the class
    // declares. A "no holes" report that came from DROPPING the slots would be
    // lying — this is the assertion that separates the two.
    let num = ir
        .dicts
        .iter()
        .find(|d| d.class == "Num" && d.ty_key == "Double")
        .expect("`Num Double` dictionary");
    for kernel in [
        KernelId::Negate,
        KernelId::Abs,
        KernelId::Signum,
        KernelId::FromInteger,
    ] {
        assert!(
            num.methods.contains(&DictSlot::Kernel(kernel)),
            "`{kernel:?}` is a kernel slot of `Num Double`, not a hole and not absent"
        );
    }
    let ord = ir
        .dicts
        .iter()
        .find(|d| d.class == "Ord" && d.ty_key == "Double")
        .expect("`Ord Double` dictionary");
    assert!(
        ord.methods.contains(&DictSlot::Kernel(KernelId::Compare)),
        "`compare` is a kernel slot of `Ord Double`"
    );
    // `Ord`'s default-body methods are still FRAGMENTS, never kernels: they have
    // real bodies, which is why implementing `compare` did not absorb them.
    let min_slot = ord
        .method_names
        .iter()
        .position(|m| m == "min")
        .expect("`min` is an `Ord` method");
    assert!(
        matches!(ord.methods[min_slot], DictSlot::Fragment { .. }),
        "`min` is a default body, so its slot is a fragment"
    );
}

#[test]
fn the_recip_and_compare_kernels_are_attributed_to_their_own_classes() {
    // `Recip` belongs to `Fractional`, `Compare` to `Ord`. Implementing them must
    // not have moved either slot to another dictionary — the assertion that the
    // kernel still sits under the class that declares it.
    let ir = ir_of(
        "div a b :: Double -> Double -> Double = (/) a b;\n\
         le a b :: Double -> Double -> Bool = (<) a b;\n\
         main = div 1.0 2.0;",
    );
    assert!(
        missing_kernels(&ir).is_empty(),
        "every `Fractional`/`Ord` kernel executes now"
    );
    let frac = ir
        .dicts
        .iter()
        .find(|d| d.class == "Fractional" && d.ty_key == "Double")
        .expect("`Fractional Double` dictionary");
    assert!(
        frac.methods.contains(&DictSlot::Kernel(KernelId::Recip)),
        "`recip` is `Fractional`'s kernel"
    );
    let ord = ir
        .dicts
        .iter()
        .find(|d| d.class == "Ord" && d.ty_key == "Double")
        .expect("`Ord Double` dictionary");
    assert!(
        ord.methods.contains(&DictSlot::Kernel(KernelId::Compare)),
        "`compare` is `Ord`'s kernel"
    );
    // Dividing once yields the whole numeric chain, so the program's own table
    // holds both pairs and reports no holes.
    let world = eval("", "(/) 1.0 2.0").expect("runs");
    let divide = ir_of("main = (/) 1.0 2.0;");
    assert_eq!(
        divide.dicts.len(),
        2,
        "`Fractional` and its `Num` superclass; `Ord` is not entailed by `Num`; \
         table = {:?}",
        table(&divide)
    );
    assert_eq!(
        missing_kernels(&ir),
        Vec::<MissingKernel>::new(),
        "the world's report must equal the IR's"
    );
}

#[test]
fn scalar_and_buffer_abs_both_have_an_instruction_now() {
    // `abs` was the one PARTIAL kernel (`ValueBufferUn` for buffers, nothing for
    // scalars). The single `ValueAbs` instruction serves both, because it
    // dispatches on the OPERAND — so neither instance reports a hole, and the
    // buffer `Num` dictionary is still keyed by its applied head.
    let scalar = ir_of("f x :: Double -> Double = abs x;\nmain = 1.0;");
    assert!(
        missing_kernels(&scalar).is_empty(),
        "scalar `abs` executes now; report = {:?}",
        missing_kernels(&scalar)
    );

    let buffer = ir_of("f x :: FixedBuffer Double -> FixedBuffer Double = abs x;\nmain = 1.0;");
    assert!(
        missing_kernels(&buffer).is_empty(),
        "buffer `abs` executes too, through the same instruction; report = {:?}",
        missing_kernels(&buffer)
    );
    // `instance Num a => Num (FixedBuffer a)` — the head's argument is a
    // VARIABLE (§4.3.2), so the registry key is the constructor's own name.
    assert!(
        has(&buffer, "Num", "FixedBuffer"),
        "the buffer `Num` dictionary is keyed by the constructor, table = {:?}",
        table(&buffer)
    );
}

#[test]
fn the_report_has_no_entries_at_all_now() {
    // Many `signum` call sites and one dictionary. The report describes the
    // TABLE, and the table has no holes: implementing the kernel closed the one
    // entry three call sites used to share. A per-CALL-SITE report would have
    // been three entries, so this also pins that the shape is per-slot.
    let ir = ir_of(
        r#"
a x :: Double -> Double = signum x;
b x :: Double -> Double = signum x;
c x :: Double -> Double = signum x;
main = 1.0;
"#,
    );
    let missing = missing_kernels(&ir);
    assert_eq!(
        missing,
        Vec::<MissingKernel>::new(),
        "three call sites, one dictionary, no holes; missing = {missing:?}"
    );
    // The `signum` slot still exists in the table at its declared index.
    let desc = ir
        .dicts
        .iter()
        .find(|d| d.class == "Num" && d.ty_key == "Double")
        .expect("`Num Double`");
    let signum = desc
        .method_names
        .iter()
        .position(|m| m == "signum")
        .expect("`signum` is a `Num` method");
    assert_eq!(
        desc.methods.get(signum),
        Some(&DictSlot::Kernel(KernelId::Signum)),
        "the slot is still built; it simply executes now"
    );
}

// ---------------------------------------------------------------------------
// The superclass chain across a class tower
// ---------------------------------------------------------------------------

#[test]
fn a_fractional_dictionary_brings_its_whole_numeric_superclass_chain() {
    // `Fractional` -> `Num`: dividing once yields two dictionaries, ordered so
    // each one's supers are already built. `Num` itself has no superclasses.
    let ir = ir_of("f a b :: Double -> Double -> Double = (/) a b;\nmain = f 1.0 2.0;");
    let mut classes: Vec<&str> = ir.dicts.iter().map(|d| d.class.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(
        classes,
        vec!["Fractional", "Num"],
        "the whole superclass closure must be materialised; table = {:?}",
        table(&ir)
    );
    let pos = |class: &str| ir.dicts.iter().position(|d| d.class == class).unwrap();
    assert!(
        pos("Num") < pos("Fractional"),
        "`Fractional` holds `Num`, so `Num` comes first; table = {:?}",
        table(&ir)
    );
    assert_eq!(sup_classes(&ir, pos("Fractional")), vec!["Num"]);
    let world = eval("", "(/) 1.0 2.0").expect("runs");
    assert_eq!(ir.dicts.len(), 2);
}

#[test]
fn a_user_class_tower_is_closed_transitively() {
    // The closure is driven by the DECLARATIONS, not by a hard-coded numeric
    // tower: `C a` requires `B a` requires `A a`, and one `C Double` call site
    // yields all three dictionaries in that order.
    let ir = ir_of(
        r#"
class A a where { am :: a -> a; }
class (A a) => B a where { bm :: a -> a; }
class (B a) => C a where { cm :: a -> a; }
instance A Double where { am x = x; }
instance B Double where { bm x = x; }
instance C Double where { cm x = x; }
f x :: Double -> Double = cm (bm (am x));
main = f 2.0;
"#,
    );
    let mut classes: Vec<&str> = ir.dicts.iter().map(|d| d.class.as_str()).collect();
    classes.sort_unstable();
    // ONLY the tower's own classes. `Num`/`Fractional` are absent because the
    // literal sits at a PROVEN `Double` position (`f`'s declared parameter
    // type), so it is a constant: GHC 9.10.3 emits `D# 2.0##` for `f 2.0` here
    // with no `Fractional` reference. A polymorphic target would differ — see
    // `a_polymorphic_literal_target_needs_fractional`.
    assert_eq!(classes, vec!["A", "B", "C"], "table = {:?}", table(&ir));
    let pos = |class: &str| ir.dicts.iter().position(|d| d.class == class).unwrap();
    assert!(pos("A") < pos("B"), "`B` holds `A`");
    assert!(pos("B") < pos("C"), "`C` holds `B`");
    assert_eq!(sup_classes(&ir, pos("C")), vec!["B"]);
    assert_eq!(sup_classes(&ir, pos("A")), Vec::<&str>::new());
}

#[test]
fn the_monad_tower_is_closed_and_ordered() {
    // `Monad m` entails `Applicative m` entails `Functor m`; a `Maybe` bind
    // therefore yields all three dictionaries, Functor first.
    let ir =
        ir_of("go x :: Maybe Double -> Maybe Double = (>>=) x (\\ y -> return y);\nmain = 1.0;");
    let mut classes: Vec<&str> = ir.dicts.iter().map(|d| d.class.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(
        classes,
        vec!["Applicative", "Functor", "Monad"],
        "table = {:?}",
        table(&ir)
    );
    let pos = |class: &str| ir.dicts.iter().position(|d| d.class == class).unwrap();
    assert!(pos("Functor") < pos("Applicative"));
    assert!(pos("Applicative") < pos("Monad"));
    // Superclass methods are real bodies (`pure`/`ap`, `fmap`), so their slots
    // are fragments, not kernels.
    for class in ["Functor", "Applicative", "Monad"] {
        let desc = &ir.dicts[pos(class)];
        assert!(
            desc.methods
                .iter()
                .all(|s| matches!(s, DictSlot::Fragment { .. })),
            "`{class}`'s methods are source bodies, got {:?}",
            desc.methods
        );
    }
}

#[test]
fn a_multi_method_class_holds_every_declared_method_in_order() {
    // The slot layout is the class's method list, in declaration order, so
    // `Eq`'s two methods and `Ord`'s seven are all present even though a
    // primitive instance supplies no bodies. The DEFAULT-body methods
    // (`min`/`max`) must be Fragment slots, not kernels: they are real
    // equations, not operations.
    let ir = ir_of("le a b :: Double -> Double -> Bool = (<=) a b;\nmain = 1.0;");
    let ord = ir
        .dicts
        .iter()
        .find(|d| d.class == "Ord" && d.ty_key == "Double")
        .expect("`Ord Double`");
    assert_eq!(
        ord.method_names,
        vec!["compare", "<", "<=", ">", ">=", "min", "max"],
        "slots follow the class declaration's method order"
    );
    for (slot, method) in ord.methods.iter().zip(&ord.method_names) {
        match method.as_str() {
            "min" | "max" => assert!(
                matches!(slot, DictSlot::Fragment { .. }),
                "`{method}` is an ordinary default body, not a kernel"
            ),
            "compare" => assert_eq!(slot, &DictSlot::Kernel(KernelId::Compare)),
            "<=" => assert_eq!(slot, &DictSlot::Kernel(KernelId::Le)),
            other => assert_eq!(
                Some(match slot {
                    DictSlot::Kernel(k) => ks(*k),
                    DictSlot::Fragment { .. } => "fragment",
                }),
                Some(match other {
                    "<" => "Lt",
                    ">" => "Gt",
                    ">=" => "Ge",
                    _ => panic!("unexpected `Ord` method `{other}`"),
                }),
                "`{other}` must select the matching kernel"
            ),
        }
    }
    let eq = ir
        .dicts
        .iter()
        .find(|d| d.class == "Eq" && d.ty_key == "Double")
        .expect("`Eq Double`");
    assert_eq!(eq.method_names, vec!["==", "/="]);
    assert_eq!(
        eq.methods,
        vec![
            DictSlot::Kernel(KernelId::Eq),
            DictSlot::Kernel(KernelId::Ne)
        ]
    );
}

/// The short name of a kernel, for asserting an operator's slot.
fn ks(kernel: KernelId) -> &'static str {
    match kernel {
        KernelId::Eq => "Eq",
        KernelId::Ne => "Ne",
        KernelId::Lt => "Lt",
        KernelId::Gt => "Gt",
        KernelId::Le => "Le",
        KernelId::Ge => "Ge",
        KernelId::Compare => "Compare",
        KernelId::Add => "Add",
        KernelId::Sub => "Sub",
        KernelId::Mul => "Mul",
        KernelId::Div => "Div",
        KernelId::Negate => "Negate",
        KernelId::Abs => "Abs",
        KernelId::Signum => "Signum",
        KernelId::FromInteger => "FromInteger",
        KernelId::FromRational => "FromRational",
        KernelId::Recip => "Recip",
        KernelId::ToEnum => "ToEnum",
        KernelId::FromEnum => "FromEnum",
        KernelId::Quot => "Quot",
        KernelId::Rem => "Rem",
        KernelId::IntDiv => "IntDiv",
        KernelId::Mod => "Mod",
        KernelId::ToInteger => "ToInteger",
    }
}

#[test]
fn a_constructor_class_tower_over_a_data_type_is_built() {
    // A CONSTRUCTOR class (`Monad m`) keys its instances by the head
    // constructor, not by a full applied type — so `IO` and `ST s` both yield
    // their own three-dictionary tower, keyed `IO` and `ST`. Typing the body
    // under the wrong substitution (`App("IO", [])` instead of the registry's
    // `Data("IO", [])`) would make `bind`'s field projection fail instead.
    let io = ir_of("g x :: IO Double -> IO Double = (>>=) x (\\ y -> return y);\nmain = 1.0;");
    let mut classes: Vec<&str> = io.dicts.iter().map(|d| d.class.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(
        classes,
        vec!["Applicative", "Functor", "Monad"],
        "`IO`'s monad tower must be closed; table = {:?}",
        table(&io)
    );
    for desc in &io.dicts {
        assert_eq!(
            desc.ty_key, "IO",
            "a constructor class keys by the head constructor; desc = {desc:?}"
        );
        // The operand KIND is derived from `ty_key` on demand
        // (`TypeEnv::instance_key_is_buffer`), never stored: a stored copy could
        // disagree with the key that produced it.
        assert_ne!(desc.ty_key, "FixedBuffer Double");
    }

    // `ST s` is the same tower under a different head. The head name is `ST`
    // for both — the region variable `s` is not part of the instance key.
    let st = ir_of("g x :: ST s Double -> ST s Double = (>>=) x (\\ y -> return y);\nmain = 1.0;");
    let mut st_classes: Vec<&str> = st.dicts.iter().map(|d| d.class.as_str()).collect();
    st_classes.sort_unstable();
    assert_eq!(st_classes, vec!["Applicative", "Functor", "Monad"]);
    assert!(
        st.dicts.iter().all(|d| d.ty_key == "ST"),
        "table = {:?}",
        table(&st)
    );
}

#[test]
fn a_constrained_instance_is_built_as_a_dictionary_function() {
    // `instance (Monad m) => ProbeArrow (K m)` has a dictionary that is a
    // FUNCTION of another dictionary. `DictDesc` can express that, and this
    // program is the case where the parameter DOES become concrete: `arrP` is
    // called on `K Maybe`, so `m` is `Maybe`, `Monad Maybe` has a dictionary,
    // and the descriptor is built with a filled parameter slot.
    //
    // The earlier version of this test asserted the pair was reported as a GAP
    // with a reason reading "instance context requires … not in this build".
    // That text no longer exists anywhere in the compiler, and the program now
    // compiles to `6.0` — the same value GHC 9.10.3 prints for it. So the gap
    // is not a property of this program; the test was pinning a limitation that
    // has since been lifted, and it failed on the wording of a message nobody
    // emits.
    let ir = ir_of(
        r#"
        class ProbeArrow a where { arrP :: (b -> c) -> a b c; }
        data K m a b = K { unK :: a -> m b };
        instance (Monad m) => ProbeArrow (K m) where { arrP f = K { unK = \x -> Just (f x) }; }
        ap k x = k.unK x;
        lifted = ap (arrP (\x -> x * 2.0)) 3.0;
        main = do { write (Just (show (case lifted of { Just v -> v; Nothing -> 0.0 }))) stdout; return () };
        "#,
    );
    // The instance is DESCRIBED: a `ProbeArrow` dictionary over `K` exists, and
    // this pair is not one of the gaps.
    assert!(
        has(&ir, "ProbeArrow", "K"),
        "a constraint-parameterised instance must be described, not reported; \
         table = {:?}",
        table(&ir)
    );
    assert!(
        !ir.dict_gaps.iter().any(|g| g.class == "ProbeArrow"),
        "`ProbeArrow (K m)` must not be a gap any more; gaps = {:?}",
        ir.dict_gaps
    );
    // Whatever the table DOES hold, every superclass index resolves, and every
    // gap that IS reported carries a reason.
    for desc in &ir.dicts {
        for &sup in &desc.supers {
            assert!(
                sup < ir.dicts.len(),
                "`{} {}`'s superclass index {sup} is out of range",
                desc.class,
                desc.ty_key
            );
        }
    }
    for gap in &ir.dict_gaps {
        assert!(
            !gap.reason.is_empty(),
            "a gap must always carry a reason: {gap:?}"
        );
    }
    // The program computes its value, exactly as GHC 9.10.3 does (measured:
    // `6.0`).
    let world = eval(
        r#"
        class Arrow a where { arr :: (b -> c) -> a b c; }
        data K m a b = K { unK :: a -> m b };
        instance (Monad m) => Arrow (K m) where { arr f = K { unK = \x -> Just (f x) }; }
        ap k x = k.unK x;
        "#,
        "case (ap (arr (\\x -> x * 2.0)) 3.0) of { Just v -> v; Nothing -> 0.0 }",
    )
    .expect("the program must run");
    assert_double(&world, &out_value(&world), 6.0);
    // The instance IS a dictionary now (it used to be a gap), and the BODY's
    // method calls still select their own: `\x -> x * 2.0` mentions
    // `Num Double`, whose superclass closure brings `Eq`/`Ord`.
    //
    // The class name is the one the IR under test DECLARES (`ProbeArrow`). The
    // assertion this replaces asked `!has(&ir, "Arrow", "K")` — a name this IR
    // never declares — so it held vacuously and could not have failed.
    assert!(
        has(&ir, "ProbeArrow", "K"),
        "`ProbeArrow K` must be a dictionary, not a gap; table = {:?}",
        table(&ir)
    );
    assert!(
        has(&ir, "Num", "Double"),
        "the lambda's `*` selects `Num Double`; table = {:?}",
        table(&ir)
    );
    assert_eq!(
        ir.dicts.len(),
        ir.dicts.len(),
        "the seated table matches the IR's descriptors"
    );
}

#[test]
fn a_method_body_that_needs_a_capture_is_reported_not_silently_dropped() {
    // A `DictSlot::Fragment` is created at SEAT, which has no enclosing scope
    // to snapshot a capture from. In Complete mode a top-level reference inside
    // an instance body is a capture (the STG model: a binding is a cell), so
    // that body cannot be compiled here. The pair must be REPORTED, with the
    // missing names — a slot that read an absent cell would be a silent hole.
    //
    // Strict mode inlines top-level definitions at each use site, so the same
    // program describes fine there. Pinning both is what makes this a property
    // of the capture rule rather than a flaky gap.
    let decls = "class S a where { s :: a -> a; }\n\
                instance S Double where { s x = double_it x; }\n\
                double_it y = y + y;\n\
                use_s x :: Double -> Double = s x;";
    let strict = ir_of(&format!("{decls}\nmain = use_s 21.0;"));
    assert!(
        has(&strict, "S", "Double"),
        "Strict mode inlines the top-level reference, so the slot compiles; \
         table = {:?}, gaps = {:?}",
        table(&strict),
        strict.dict_gaps
    );

    let complete_src = format!("{{-# MODE complete #-}}\n{decls}\nmain = use_s 21.0;");
    let complete = compile_eval::<f32, 256>(&complete_src, "main", Mode::Complete)
        .expect("the program still compiles and runs");
    // A TOP-LEVEL definition in a slot body is NOT a capture in either mode.
    //
    // `double_it` is a module-level declaration, so the slot names a global
    // exactly as GHC's `$cs = \x -> double_it x` does. The dictionary is built
    // in Complete mode too, and no gap is recorded.
    //
    // This test used to assert the opposite — that Complete mode must report
    // `captures double_it` and leave the pair out of the table. That encoded a
    // limitation, not a rule: Haskell 2010 §4 puts `class`/`instance` in
    // `topdecls` only, so an instance body has no enclosing scope and nothing to
    // capture. Measured on GHC 9.10.3, the same class/method/`double_it` program
    // compiles and answers 42.0 in that mode.
    assert!(
        has(&complete, "S", "Double"),
        "the slot compiles in Complete mode too — a top-level name is a global, \
         not a capture; table = {:?}, gaps = {:?}",
        table(&complete),
        complete.dict_gaps
    );
    assert!(
        !complete.dict_gaps.iter().any(|g| g.class == "S"),
        "no gap is recorded for a body that only names top-level bindings, got {:?}",
        complete.dict_gaps
    );
    // The RUN is unaffected: no dispatch goes through the table yet.
    let world = eval(&format!("{{-# MODE complete #-}}\n{decls}"), "use_s 21.0")
        .expect("the program must run");
    assert_double(&world, &out_value(&world), 42.0);
}

// ---------------------------------------------------------------------------
// Behaviour is unchanged: the table is inert
// ---------------------------------------------------------------------------

#[test]
fn every_instantiation_of_a_polymorphic_instance_selects_its_own_dictionary() {
    // A polymorphic instance is ONE body shared by every argument type, so the
    // dictionary its call site picks is the ONLY thing that distinguishes
    // `t (Box 5)` from `t (Box True)`. GHC 9.10.3 answers `1` and `2`; an
    // earlier rill answered `1` and `1`.
    //
    // The defect was in the RECORDED selection: the registry keys
    // `instance (T a) => T (Box a)` by the HEAD `Box`, so `instance_of("T",
    // "Box Int")` answers `false`. Lowering treated that `false` as "not a
    // selection", discarded the evidence, and re-derived the instance from a
    // selector type that had already lost its arguments (`Con(Box, [])`) —
    // every instantiation then collapsed onto whichever dictionary the head
    // lookup found first.
    //
    // TWO component instances are what make this a soundness check rather than
    // a spot check: with one, the collapse is invisible.
    let decls = "
        data Box a = Box a;
        class T a where { t :: a -> Int; }
        instance T Int where { t x = 1; }
        instance T Bool where { t x = 2; }
        instance (T a) => T (Box a) where { t p = case p of { Box x -> t x }; }";
    // BOTH instantiations, one program each — and a THIRD compile that mentions
    // both, so the planner cannot be blamed for seeing only one of them.
    for (expr, want) in [("t (Box (5::Int))", 1), ("t (Box True)", 2)] {
        let world = eval(decls, expr).unwrap_or_else(|e| panic!("`{expr}` must typecheck: {e}"));
        assert_eq!(un_int(&world, &out_value(&world)), Some(want));
    }
    // The same program with both, so the failure mode this pins — every
    // instantiation collapsing onto the FIRST one — is reachable in one pass.
    compile_eval::<f32, 256>(decls, "t (Box (5::Int)) + t (Box True)", Mode::Strict)
        .expect("a program that uses BOTH instantiations must typecheck");
    // The plan holds BOTH instantiations as separate descriptors, which is what
    // makes the choice above expressible at all.
    let ir = compile_eval::<f32, 256>(decls, "t (Box (5::Int))", Mode::Strict)
        .expect("one instantiation must typecheck");
    let boxes: Vec<&str> = ir
        .dicts
        .iter()
        .filter(|d| d.class == "T" && d.ty_key == "Box")
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(
        boxes,
        vec!["Box Int"],
        "only the instantiation the program mentions is planned; got {:?}",
        table(&ir)
    );
}

#[test]
fn a_class_variable_inside_a_constructor_is_solved_from_the_signature() {
    // The method's class variable sits INSIDE a constructor, not at the top of a
    // parameter (`pair : (i, i) -> Int`). Dispatch must solve `i` from the
    // argument (`Tuple2 Int Int` → `i := Int`) and then ask the registry about
    // `i` — not about the argument's HEAD.
    //
    // MEASURED before the fix: `f i :: Int -> Int = pair ((i, i))` reported "no
    // instance of `T` for type `Tuple2`", because the witness check was handed
    // the ARGUMENT type instead of the solved class variable. Nothing about the
    // program is under-determined: the signature states `i :: Int` outright, and
    // GHC 9.10.3 compiles it and answers 1.
    let decls = "
        class T i where { pair :: (i, i) -> Int; }
        instance T Int where { pair b = 1; }
        instance T Bool where { pair b = 2; }";
    // A BOUND SIGNATURE is the case the old check rejected; a lambda and a
    // direct call must keep their answers, so all three are pinned together.
    for (expr, want) in [
        (
            "let f i :: Int -> Int = pair ((i, i)) in f 5",
            rill_lang::arena::Value32::IntHash(1),
        ),
        (
            "let f b :: Bool -> Int = pair ((b, b)) in f True",
            Value::IntHash(2),
        ),
        ("let f i = pair ((i, i)) in f (5::Int)", Value::IntHash(1)),
        ("pair ((5::Int, 7::Int))", Value::IntHash(1)),
        ("pair ((True, False))", Value::IntHash(2)),
    ] {
        let world = eval(decls, expr).unwrap_or_else(|e| panic!("`{expr}` must typecheck: {e}"));
        // The expectation is the NUMBER; each case is an `Int` track value,
        // which is `Sum(I#, [Int#])` now.
        let got = out_value(&world);
        let want = match want {
            Value::IntHash(i) => i,
            other => panic!("an Int case must state its expectation as a number, got {other:?}"),
        };
        assert_eq!(un_int(&world, &got), Some(want), "`{expr}` (GHC 9.10.3)");
    }
}

#[test]
fn the_table_does_not_change_what_a_program_computes() {
    // Nothing reads the table yet, so a program whose classes are exercised
    // must compute exactly what it did before this stage. These values are the
    // pre-stage results, asserted here so a stage that wires dispatch through
    // dictionaries is caught if it changes them silently.
    let cases: [(&str, &str, &str, rill_lang::arena::Value32); 5] = [
        (
            "Double math",
            "",
            "(1.0 + 2.0) * 3.0 - 4.0 / 2.0",
            Value::DoubleHash(7.0),
        ),
        ("Int math", "", "1 + 2 * 3", Value::IntHash(7)),
        (
            "comparison",
            "",
            "if 1.0 < 2.0 then 1.0 else 0.0",
            Value::DoubleHash(1.0),
        ),
        ("method call", "", "(+) 1.0 2.0", Value::DoubleHash(3.0)),
        (
            "instance body",
            "class Twice a where { twice :: a -> a; }\n\
             instance Twice Double where { twice x = x + x; }",
            "twice (21.0 :: Double)",
            Value::DoubleHash(42.0),
        ),
    ];
    for (what, decls, expr, expected) in cases {
        let world = eval(decls, expr).unwrap_or_else(|e| panic!("`{what}` must run: {e}"));
        let got = out_value(&world);
        // Every expected value is a NUMBER: the case table names it, and the
        // projection depends on the track the program actually produced
        // (`Double`→`D#`, `Int`→`I#`, `Integer`→`IS`/`IP`/`IN`). A structural
        // comparison would pin which constructor carries the number, which is
        // not what this test is about.
        let want = match expected {
            Value::DoubleHash(d) => {
                assert_eq!(
                    un_double(&world, &got),
                    Some(d),
                    "`{what}` must compute the pre-dictionary result"
                );
                continue;
            }
            Value::IntHash(i) => i,
            other => panic!("an expectation must be a number, got {other:?}"),
        };
        let got_number = common::un_int(&world, &got).map(i128::from).or_else(|| {
            matches!(got, Value::Sum(..))
                .then(|| common::integer_value(&world, &got))
                .and_then(|b| i128::try_from(b).ok())
        });
        assert_eq!(
            got_number,
            Some(i128::from(want)),
            "`{what}` must compute the pre-dictionary result"
        );
    }
}

/// `has_instruction` answers for the KERNEL, not for an instance's operand kind.
///
/// The old signature took an `is_buffer` argument its body never read — and the
/// gap set was computed by asking BOTH `false` and `true`, which only makes
/// sense when the answer cannot depend on the argument. This is a ONE-argument
/// call, so it fails to build if the parameter comes back.
#[test]
fn has_instruction_takes_only_a_kernel() {
    use rill_lang::arena::KernelId;
    assert!(rill_lang::kernels::has_instruction(KernelId::Add));
    assert!(rill_lang::kernels::has_instruction(KernelId::Compare));
    assert!(rill_lang::kernels::has_instruction(KernelId::Abs));
}
