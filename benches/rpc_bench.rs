use blaze::{
    backend::local,
    daemon::{
        apply_deltas,
        protocol::{read_frame, write_frame, ByteDelta, DaemonRequest, SavePayload},
    },
    lsp::rpc,
};
use criterion::{criterion_group, criterion_main, Criterion};
use ropey::Rope;
use std::hint::black_box;

fn benchmarks(c: &mut Criterion) {
    let change = ByteDelta {
        start_byte: 524288,
        end_byte: 524289,
        replacement: "🔥".into(),
    };
    let base = Rope::from_str(&"a".repeat(1024 * 1024));
    c.bench_function("apply one byte delta to 1 MiB mirror", |b| {
        b.iter(|| apply_deltas(black_box(&base), std::slice::from_ref(&change)).unwrap())
    });
    let req = DaemonRequest::SaveFile {
        path: "demo.rs".into(),
        expected_sha256: [1; 32],
        force: false,
        payload: SavePayload::Deltas(vec![change]),
    };
    let mut wire = Vec::new();
    c.bench_function("binary delta frame encode and decode", |b| {
        b.iter(|| {
            wire.clear();
            write_frame(&mut wire, black_box(&req)).unwrap();
            black_box(read_frame::<DaemonRequest>(wire.as_slice()).unwrap())
        })
    });
    let file = tempfile::NamedTempFile::new().unwrap();
    base.write_to(file.as_file()).unwrap();
    c.bench_function("conflict fingerprint 1 MiB", |b| {
        b.iter(|| local::stamp(black_box(file.path())).unwrap())
    });
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    c.bench_function("LSP message framing", |b| {
        b.iter(|| {
            rt.block_on(async {
                wire.clear();
                rpc::write_message(&mut wire, black_box(br#"{"jsonrpc":"2.0","id":1}"#))
                    .await
                    .unwrap();
                black_box(rpc::read_message(&mut wire.as_slice()).await.unwrap())
            })
        })
    });
}
criterion_group!(benches, benchmarks);
criterion_main!(benches);
