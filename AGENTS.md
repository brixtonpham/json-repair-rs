# json-repair-rs

Blazing-fast, zero-dependency Rust drop-in replacement for `json-repair` (`mangiucugna/json_repair`), exposed to Python via PyO3 + maturin (`abi3-py39`).

## Architecture

- `src/value.rs` — Owned `JsonValue` AST with insertion-ordered `JsonObject` (O(1) key lookup without external crates) and arbitrary-precision `BigInt` support.
- `src/parser.rs` — Pure-Rust, `#![forbid(unsafe_code)]`, O(n) single-pass state-machine parser and repair engine (with lookahead caching, binary-searched array quote parity, incremental row-length tracking, and zero-copy duplicate-key splitting).
- `src/repair.rs` — Top-level repair orchestration, fast-path valid JSON parser, strict mode validation, `stream_stable` handling, and repair log entries.
- `src/serialize.rs` — Pure-Rust JSON serializer matching Python `json.dumps` formatting (`ensure_ascii`, `indent`, `separators`, `sort_keys`, `allow_nan`).
- `src/lib.rs` — Public Rust API and PyO3 module (`json_repair_rs._core`) constructing Python objects (`PyDict`, `PyList`, `PyString`, `PyInt`, `PyFloat`, `PyBool`, `PyNone`) directly without intermediate serialization.
- `python/json_repair_rs/` — Drop-in Python API (`repair_json`, `loads`, `load`, `from_file`, `cli`, `JSONReturnType`, `py.typed`).

## Development commands

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --lib --features extension-module -- -D warnings
cargo test
.venv/bin/maturin develop --release
.venv/bin/pytest
.venv/bin/python benchmarks/bench.py
scripts/attribution-guard.sh files
```

## Conventions

- Pure Rust core stays `#![forbid(unsafe_code)]` with zero non-PyO3 Cargo dependencies.
- Maintain strict O(n) linear complexity on adversarial/truncated LLM inputs; every lookahead heuristic must be cached or bounded.
- Keep `import json_repair_rs as json_repair` 100% drop-in compatible with upstream `json_repair` public signatures and semantics.
- Git author/committer: `Brixton Pham <117471232+brixtonpham@users.noreply.github.com>`. No AI attribution in commits, code, or docs.
