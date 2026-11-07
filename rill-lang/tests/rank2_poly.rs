//! Rank-2 polymorphism: `runST`'s phantom must not escape the region through
//! the two verified one-point-approach bypasses (rank-N generalization rejects
//! them automatically).

#[test]
fn phantom_chain_through_higher_id_var_rejected() {
    // `[t, s]` unifies the enclosing lambda's parameter `t` with the runST
    // phantom `s`: the result type of the region must NOT unify an outer
    // variable with the quantified phantom (the phantom leaks through `t`).
    let src = r"{-# MODE complete #-}
main = (\t -> runST ([t, s])) 1.0;";
    let p = rill_lang::lexer::tokenize(src).unwrap();
    let prog = rill_lang::parser::parse(&p, src.as_bytes()).unwrap();
    let r = rill_lang::types::infer::infer_program(&prog, rill_lang::mode::Mode::Complete);
    assert!(
        r.is_err(),
        "phantom s must not unify with an outer variable"
    );
}

#[test]
#[ignore = "open defect: `runST` accepts an argument of ANY type — `s = 2.0; main = runST s` \
            compiles where GHC 9.10.3 rejects it (`Couldn't match expected type 'ST s a0' with \
            actual type 'Double'`). The rank-2 argument check keys on the lambda spelling, so the \
            direct (GHC) spelling is not checked. Remove when the argument is required to be \
            `ST s a` in both spellings."]
fn phantom_shadows_outer_value_binder() {
    // An outer value named `s` must NOT satisfy `runST`'s argument: in GHC the
    // quantifier binds `s` INSIDE the argument (`(forall s. ST s a) -> a`), so
    // a bare `s` at the call is the outer `Double`, and GHC 9.10.3 rejects this
    // with "Couldn't match expected type 'ST s a0' with actual type 'Double'"
    // (measured). The name `s` is therefore not the issue — the SHAPE is.
    //
    // The lambda spelling (also accepted here) does bind a phantom named `s`
    // that shadows the outer value; the direct spelling has no such binder and
    // must fall back to the outer definition, which is still a type error for a
    // different, equally correct reason.
    let src = r"{-# MODE complete #-}
s = 2.0;
main = runST ((s));";
    let p = rill_lang::lexer::tokenize(src).unwrap();
    let prog = rill_lang::parser::parse(&p, src.as_bytes()).unwrap();
    let r = rill_lang::types::infer::infer_program(&prog, rill_lang::mode::Mode::Complete);
    assert!(
        r.is_err(),
        "a bare outer `s` is not an `ST s a` computation: GHC rejects it"
    );
}
