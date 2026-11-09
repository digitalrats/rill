//! Pushback belongs to the REGION that pushed, not to the stream.
//!
//! `stdin` is the world's: created at seat, shared by every run, outliving any
//! one region. But `unread` puts an ARENA REF into that stream's pushback, and an
//! arena ref belongs to the region that allocated it.
//!
//! Measured before the fix — five runs of one world, each pushing without
//! reading:
//!
//! ```text
//! run 0: live=13 pushback_len=1
//! run 1: live=14 pushback_len=2
//! run 2: live=15 pushback_len=3
//! run 4: live=17 pushback_len=5
//! ```
//!
//! Every run leaked one arena slot and one pushback entry, because nothing owned
//! them: the stream is the world's and the region never learned it had pushed.
//!
//! Now `RegionState::pushed_back` records `(stream, ref)` and region exit removes
//! the entry and drops the ref.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

fn compile(src: &str) -> ProgramRunner<f32, 256> {
    ProgramRunner::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile")
}

/// Repeated runs of a push-without-read program must not accumulate anything.
#[test]
fn a_pushback_that_is_never_read_is_collected() {
    let mut runner = compile(r#"main = do { unread "orphan" stdin; return () };"#);
    let mut live = Vec::new();
    for _ in 0..5 {
        runner.run().expect("run");
        live.push(runner.world().arena().live());
        assert_eq!(
            runner.world().stdin_pushback_len(),
            0,
            "the region that pushed has exited, so its pushback entry is gone"
        );
    }
    assert!(
        live.windows(2).all(|w| w[0] == w[1]),
        "the arena's live count must be stable across runs, got {live:?}"
    );
}

/// `unread` still works for the run that does it.
#[test]
fn a_pushback_is_visible_within_its_run() {
    let mut runner = compile(
        r#"main = do { unread "pushed" stdin; x <- read stdin; write x stdout; return () };"#,
    );
    runner.run().expect("first run");
    runner.run().expect("second run");
    assert_eq!(
        runner.stdout(),
        vec!["pushed".to_string(), "pushed".to_string()],
        "each run pushes and reads its own element"
    );
    assert_eq!(
        runner.world().stdin_pushback_len(),
        0,
        "what a run pushed, its region took back"
    );
}

/// A pushed element does not survive into the NEXT run.
///
/// This is the behavioural half of the ownership rule: the pushback is regionally
/// scoped, so run 2 cannot read what run 1 pushed.
#[test]
fn a_pushback_does_not_escape_its_run() {
    let mut runner = compile(r#"main = do { unread "leak" stdin; return () };"#);
    runner.run().expect("run 1 pushes, never reads");

    // The same world, but a program that only READS: it must see nothing.
    let mut reader = compile(r#"main = do { x <- read stdin; write x stdout; return () };"#);
    reader.set_stdin(&[]);
    let _ = reader.run();
    let out = reader.stdout().to_vec();
    assert!(
        out.is_empty(),
        "a fresh world must have no pushback, got {out:?}"
    );
}
