use rill_lang::mode::Mode;
#[test]
fn zsh() {
    let cases = [
        ("base_ctor", "p = (,) 1 2;\nmain = 1.0;"),
        ("base_lit", "p = (1, 2);\nmain = 1.0;"),
        (
            "user_decl",
            "data Tuple2 = MyPair Double;\np = (,) 1 2;\nmain = 1.0;",
        ),
        (
            "user_lit",
            "data Tuple2 = MyPair Double;\np = (1, 2);\nmain = 1.0;",
        ),
        (
            "user_other",
            "data Q = MyPair Double;\np = (,) 1 2;\nmain = 1.0;",
        ),
        (
            "user_t3",
            "data Tuple3 = MyT Double;\np = (,,) 1 2 3;\nmain = 1.0;",
        ),
    ];
    for (t, src) in cases {
        match rill_lang::compile_eval::<f32, 256>(src, "main", Mode::Strict) {
            Ok(_) => println!("ZSH {t:11} ok"),
            Err(e) => println!(
                "ZSH {t:11} {}",
                e.to_string().chars().take(95).collect::<String>()
            ),
        }
    }
}
