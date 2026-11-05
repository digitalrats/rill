use rill_lang::ast::Expr;
use rill_lang::lexer;
use rill_lang::parser;

fn parse_str(src: &str) -> Result<rill_lang::ast::Program, rill_lang::CompileError> {
    let tokens = lexer::tokenize(src).unwrap();
    parser::parse(&tokens, src.as_bytes())
}

#[test]
fn parses_main_with_where() {
    let prg = parse_str("main = myFilter where { myFilter = sin 440.0; }").unwrap();
    let main = prg.main_decl().unwrap();
    assert_eq!(main.where_decls().len(), 1);
}

#[test]
fn parses_main_with_where_layout() {
    let prg = parse_str("main = myFilter where\n    myFilter = sin 440.0;\n    gain = 1.0 * 0.5\n")
        .unwrap();
    let main = prg.main_decl().unwrap();
    assert_eq!(main.where_decls().len(), 2);
    assert_eq!(main.where_decls()[0].name(), "myFilter");
    assert_eq!(main.where_decls()[1].name(), "gain");
}

#[test]
fn parses_main_simple() {
    let prg = parse_str("main = sine 440.0 0.5").unwrap();
    let main = prg.main_decl().unwrap();
    // The unary core curries a multi-argument application into a right-nested
    // chain of single-argument `ApplyExpr` nodes:
    // `sine 440.0 0.5` => `ApplyExpr(ApplyExpr(Ref sine, [440.0]), [0.5])`.
    assert!(
        matches!(
            main.body(),
            Expr::ApplyExpr { callee, args, .. }
                if args.len() == 1
                    && matches!(
                        callee.as_ref(),
                        Expr::ApplyExpr { callee, args, .. }
                            if args.len() == 1
                                && matches!(callee.as_ref(), Expr::Ref(n, _) if n == "sine")
                    )
        ),
        "expected a curried ApplyExpr chain rooted at `sine`"
    );
}

#[test]
fn empty_program_is_rejected() {
    assert!(parse_str("").is_err());
}

#[test]
fn parses_top_level_multi_def() {
    let prg = parse_str("sq x = x * x; main = sq 0.5").unwrap();
    assert_eq!(prg.decls.len(), 2);
}

#[test]
fn parses_let_expression() {
    let prg = parse_str("main = let g = 1.0 * 0.5 in g").unwrap();
    let main = prg.main_decl().unwrap();
    assert!(matches!(main.body(), Expr::Let { .. }));
}
