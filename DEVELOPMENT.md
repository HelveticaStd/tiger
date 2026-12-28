## Benchmarks

First, create config files in `benches/`. Copy the `.example` files and adjust the paths for your system.

Whole system benchmarks are run with:
```
cargo bench -p vic3-tiger
```
They support baselines with:
```
cargo bench -p vic3-tiger -- --save-baseline my_baseline
cargo bench -p vic3-tiger -- --baseline my_baseline
```

Internal benchmarks are run with:
```
cargo bench --features=internal_benches
```
They do not support baselines

## Editor integration

`tiger-lsp` runs `vic3-tiger --serve` and `vic3-tiger --serve-syntax` in the background. Their requests and responses are described in [serve.md](serve.md). Update it when you change the protocol.
