use rill_lang::mode::Mode;
#[test]
fn probe() {
    let src = "main = do { xs <- fromList (list); ys <- toList xs; return () };";
    let ir = rill_lang::compile(src, Mode::Complete).unwrap();
    let mut all: Vec<(String, &rill_lang::ir::FragmentIr)> = vec![];
    for d in &ir.decls {
        if let Some(f) = d.fragment.as_ref() {
            all.push((d.name.clone(), f));
        }
    }
    for (i, f) in ir.fragments.iter().enumerate() {
        all.push((format!("frag{i}"), f.as_ref()));
    }
    for (n, f) in all {
        let has_exhaustive_issue = f
            .value_blocks
            .iter()
            .any(|b| matches!(b.term, rill_lang::ir::ValueTerm::BranchCtor { .. }))
            && f.value_blocks.iter().any(|b| {
                b.instrs
                    .iter()
                    .any(|i| matches!(i, rill_lang::ir::ValueInstr::ValueSetError))
            });
        if !has_exhaustive_issue {
            continue;
        }
        println!(
            "D {n}: blocks={} result={:?}",
            f.value_blocks.len(),
            f.result_reg
        );
        for (bi, b) in f.value_blocks.iter().enumerate() {
            println!(
                "D  blk{bi} in={} out={} term={:?}",
                b.depth_in, b.depth_out, b.term
            );
            for i in &b.instrs {
                let (x, y) = i.stack_effect();
                println!("D    -{x} +{y} {i:?}");
            }
        }
        return;
    }
}
