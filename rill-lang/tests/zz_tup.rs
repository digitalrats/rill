use rill_lang::mode::Mode;
#[test]
fn ztup() {
    for (tag, src) in [
        (
            "pairpat",
            "main = case ((1.0, 2.0)) of { Tuple2 a b -> a + b };",
        ),
        (
            "pairlit",
            "main = case ((1.0, 2.0)) of { (a, b) -> a + b };",
        ),
        (
            "mkpair",
            "p = Tuple2 1.0 2.0; main = case p of { Tuple2 a b -> a + b };",
        ),
    ] {
        match rill_lang::compile_eval::<f32, 256>(src, "main", Mode::Strict) {
            Ok(_) => println!("ZTUP {tag:8} ok"),
            Err(e) => println!(
                "ZTUP {tag:8} {}",
                e.to_string().chars().take(100).collect::<String>()
            ),
        }
    }
}
