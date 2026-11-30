use rill_lang::ast::Expr;
use rill_lang::lexer;
use rill_lang::parser;

fn parse_str(src: &str) -> Result<rill_lang::ast::Module, rill_lang::CompileError> {
    let tokens = lexer::tokenize(src).unwrap();
    parser::parse(&tokens, src.as_bytes())
}

#[test]
fn parses_main_with_where() {
    let prg = parse_str("main = myFilter where { myFilter = sin 440.0; }").unwrap();
    let main = prg.decl_named("main").unwrap();
    assert_eq!(main.where_decls().len(), 1);
}

#[test]
fn parses_main_with_where_layout() {
    let prg = parse_str("main = myFilter where\n    myFilter = sin 440.0;\n    gain = 1.0 * 0.5\n")
        .unwrap();
    let main = prg.decl_named("main").unwrap();
    assert_eq!(main.where_decls().len(), 2);
    assert_eq!(main.where_decls()[0].name(), "myFilter");
    assert_eq!(main.where_decls()[1].name(), "gain");
}

#[test]
fn parses_main_simple() {
    let prg = parse_str("main = sine 440.0 0.5").unwrap();
    let main = prg.decl_named("main").unwrap();
    // The unary core curries a multi-argument application into a right-nested
    // chain of single-argument `Apply` nodes:
    // `sine 440.0 0.5` => `Apply(Apply(Ref sine, 440.0), 0.5)`.
    //
    // One argument per node is the NODE'S TYPE, so the assertion is about the
    // SPINE's depth: two nested applications rooted at `sine`.
    assert!(
        matches!(
            main.body(),
            Expr::Apply { callee, .. }
                if matches!(
                    callee.as_ref(),
                    Expr::Apply { callee, .. }
                        if matches!(callee.as_ref(), Expr::Ref(n, _, _) if n == "sine")
                )
        ),
        "expected a curried Apply chain rooted at `sine`"
    );
}

#[test]
fn an_empty_module_is_legal() {
    // Haskell 2010 §5.1: `body → { impdecls }` and `decls → { }` both admit
    // ZERO entries, so a module with no declarations is a module. This used to
    // be rejected, which is why the Prelude's text carried a dummy
    // `__prelude_end = ()` terminator to satisfy the parser.
    //
    // Refusing an empty PROGRAM is a different question, and it lives with the
    // entry contract: `ProgramRunner` reports "`main` is not defined in this
    // module", measured — an empty source and a `module M where` with no
    // bindings both compile-and-run as modules and are refused as programs.
    assert!(parse_str("").is_ok());
    assert!(parse_str("module M where").is_ok());
}

#[test]
fn parses_top_level_multi_def() {
    let prg = parse_str("sq x = x * x; main = sq 0.5").unwrap();
    assert_eq!(prg.decls.len(), 2);
}

#[test]
fn parses_let_expression() {
    let prg = parse_str("main = let g = 1.0 * 0.5 in g").unwrap();
    let main = prg.decl_named("main").unwrap();
    assert!(matches!(main.body(), Expr::Let { .. }));
}
