use rill_lang::mode::Mode;
use rill_lang::{ffi::ForeignRegistry, ProgramRunner, WorldConfig};
#[test]
fn zreg() {
    // The register-level rule: a variable used TWICE survives a conversion.
    // Expressible without the removed kernels by using a literal annotation.
    for (tag, src) in [
        ("twice",   "g :: Int -> String;\ng x = concat_string (show x) (show x);\nmain = do { write (Just (g 7)) stdout; return () };"),
        ("mix",     "g :: Int -> String;\ng x = concat_string (show (x :: Int)) (show x);\nmain = do { write (Just (g 7)) stdout; return () };"),
        ("lit-twice","g :: Int -> String;\ng x = concat_string (show (7 :: Int)) (show x);\nmain = do { write (Just (g 7)) stdout; return () };"),
    ] {
        let mut r = ProgramRunner::<f32, 256>::from_source(src, WorldConfig { ffi: Some(ForeignRegistry::new()), ..Default::default() }).unwrap();
        match r.run() { Ok(()) => println!("ZREG {tag:9}: {:?}", r.stdout()), Err(e) => println!("ZREG {tag:9}: ERR {}", e.to_string().chars().take(40).collect::<String>()) }
    }
    let _ = Mode::Strict;
}
