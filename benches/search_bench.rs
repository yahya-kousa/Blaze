use blaze::buffer::search::Search;
use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use ropey::Rope;

fn search(c: &mut Criterion) {
    let rope = Rope::from_str(&"aaaaéaa火".repeat(100_000));
    let mut scratch = Search::default();
    let mut group = c.benchmark_group("rope search");
    group.throughput(Throughput::Bytes(rope.len_bytes() as u64));
    group.bench_function("absent literal", |b| {
        b.iter(|| scratch.find(&rope, "absent", 0, false))
    });
    group.bench_function("last overlapping match", |b| {
        b.iter(|| scratch.find(&rope, "aaa", rope.len_chars(), true))
    });
    group.finish();
}
criterion_group!(benches, search);
criterion_main!(benches);
