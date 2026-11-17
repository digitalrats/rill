use rill_lang::mode::Mode;
#[test]
fn zod() {
    for (t, src) in [
        ("decl_only", "data Tuple2 = MyPair Double;\nmain = 1.0;"),
        (
            "decl_use",
            "data Tuple2 = MyPair Double;\np = MyPair 2.0;\nmain = 1.0;",
        ),
        (
            "do",
            "data Tuple2 = MyPair Double;\nmain = do { write (Just \"x\") stdout; return () };",
        ),
    ] {
        match rill_lang::compile_eval::<f32, 256>(src, "main", Mode::Strict) {
            Ok(_) => println!("ZOD {t:10} ok"),
            Err(e) => println!(
                "ZOD {t:10} {}",
                e.to_string().chars().take(105).collect::<String>()
            ),
        }
    }
}
