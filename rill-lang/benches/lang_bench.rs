//! Benchmarks for rill-lang: compilation and runtime throughput.
//!
//! Run with: `cargo bench -p rill-lang --bench lang_bench`

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use rill_core::traits::Algorithm;
use rill_lang::{compile, RillProgram};

const BLOCK: usize = 256;

fn make_input() -> Vec<f32> {
    (0..BLOCK).map(|i| (i as f32 * 0.017).sin() * 0.7).collect()
}

fn build(src: &str) -> RillProgram<f32, 256> {
    compile::<f32>(src).expect("program compiles")
}

fn bench_compile(c: &mut Criterion) {
    let programs = [
        ("gain", "main = _ * 0.5"),
        ("chain", "main = _ * 0.5 : abs : (_ * 2.0)"),
        ("feedback", "main = min ~ (_ * 0.5)"),
        (
            "mixed",
            "main = (_ * 0.5) <: (_ , _ * 0.5) :> (min ~ (_ * 0.7))",
        ),
    ];
    let mut group = c.benchmark_group("compile");
    for (name, src) in programs {
        group.bench_with_input(BenchmarkId::from_parameter(name), &src, |b, &src| {
            b.iter(|| {
                let prog = compile::<f32>(black_box(src)).unwrap();
                black_box(prog);
            });
        });
    }
    group.finish();
}

fn bench_runtime(c: &mut Criterion) {
    let input = make_input();
    let programs = [
        ("feedforward_gain", "main = _ * 0.5"),
        ("feedforward_chain", "main = _ * 0.5 : abs : (_ * 2.0)"),
        ("feedback_leaky", "main = min ~ (_ * 0.5)"),
        ("delay", "main = _ @ 4"),
        ("split_merge", "main = _ <: (_ , _ * 0.5) :> +"),
        ("param", "main g = _ * g"),
        ("smooth", "main g = smooth g 10.0 44100.0"),
    ];
    let mut group = c.benchmark_group("runtime");
    group.throughput(criterion::Throughput::Elements(BLOCK as u64));
    for (name, src) in programs {
        let mut prog = build(src);
        let mut out = vec![0.0f32; BLOCK];
        group.bench_function(name, |b| {
            b.iter(|| {
                prog.process(Some(black_box(&input)), black_box(&mut out))
                    .unwrap();
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_compile, bench_runtime);
criterion_main!(benches);
