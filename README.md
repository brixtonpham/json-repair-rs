# json-repair-rs

[![PyPI version](https://img.shields.io/pypi/v/json-repair-rs.svg)](https://pypi.org/project/json-repair-rs/)
[![PyPI downloads/month](https://img.shields.io/pypi/dm/json-repair-rs.svg)](https://pypistats.org/packages/json-repair-rs)
[![Total downloads](https://static.pepy.tech/badge/json-repair-rs)](https://pepy.tech/projects/json-repair-rs)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/brixtonpham/json-repair-rs/blob/main/LICENSE)
[![Python 3.9–3.14 (abi3)](https://img.shields.io/badge/python-3.9%E2%80%933.14%20(abi3)-blue.svg)](https://github.com/brixtonpham/json-repair-rs/blob/main/pyproject.toml)
[![Rust: zero unsafe](https://img.shields.io/badge/rust-forbid(unsafe__code)-orange.svg)](https://github.com/brixtonpham/json-repair-rs/blob/main/src/lib.rs)
[![Upstream Compatibility](https://img.shields.io/badge/upstream%20core%20tests-396%2F396%20(100%25)-brightgreen.svg)](https://github.com/brixtonpham/json-repair-rs#upstream-compatibility)

**A fast, zero-dependency Rust drop-in replacement for [`json-repair`](https://github.com/mangiucugna/json_repair).**

Built with pure Rust (`#![forbid(unsafe_code)]`, zero non-PyO3 Cargo dependencies) and `abi3-py39` PyO3 wheels. Up to **44x faster** on real-world broken LLM JSON outputs with **6x smaller Python heap** in string mode, strict **O(n)** linear time, and **100% pass rate** on upstream's core & performance test suites.

---

## Install & 1-Line Drop-In Swap

```bash
pip install json-repair-rs
# or
uv add json-repair-rs
```

Swap one import line — zero other code changes:

```python
import json_repair_rs as json_repair

# Repair broken LLM output to a valid JSON string (zero intermediate Python objects)
fixed = json_repair.repair_json("```json\n{'tool': 'search', 'ok': True, 'items': [1, 2,\n```")
# -> '{"tool": "search", "ok": true, "items": [1, 2]}'

# Decode directly into Python objects (PyDict/PyList/PyString constructed in Rust)
obj = json_repair.loads("Here is the JSON: {unquoted: 'value', count: 42,}")
# -> {'unquoted': 'value', 'count': 42}

# Stream-safe repair for partial LLM tokens
partial = json_repair.repair_json('{"key": "val\\n', stream_stable=True)
# -> '{"key": "val\\n"}'
```

---

## Benchmarks

Measured against upstream `json_repair` v0.64.10 on Apple Silicon (`Darwin arm64`, Python 3.14.10, `--release` LTO build). Every workload asserts **exact output equality** before timing. Reproduce locally with `python benchmarks/bench.py`.

### Speed (lower is better)

| Workload | Input Size | `json_repair` (Python) | `json_repair_rs` (Rust) | Speedup |
|---|---:|---:|---:|---:|
| Small LLM tool call (`repair_json`) | 238 B | 86.0 us | **2.6 us** | **32.8x** |
| Small LLM tool call (`loads`) | 238 B | 81.6 us | **2.3 us** | **34.9x** |
| Issue #245: 1,000-line truncated tool call (`loads`) | 116.1 KB | 37.46 ms | **0.85 ms** | **44.1x** |
| Issue #245: 1,000-line truncated tool call (`repair_json`) | 116.1 KB | 37.28 ms | **0.84 ms** | **44.6x** |
| Large nested agent payload (`repair_json`) | 110.8 KB | 31.84 ms | **0.89 ms** | **35.8x** |
| Large nested agent payload (`loads`) | 110.8 KB | 33.84 ms | **0.98 ms** | **34.6x** |
| Batch of 500 mixed broken LLM outputs (`repair_json`) | 27.8 KB | 14.85 ms | **0.79 ms** | **18.9x** |
| Batch of 500 mixed broken LLM outputs (`loads`) | 27.8 KB | 14.17 ms | **0.68 ms** | **21.0x** |

```text
Issue #245 (1,000-line truncated LLM tool call, 116.1 KB, repair_json)
json_repair     ████████████████████████████████████████████  37.28 ms
json_repair_rs  █                                              0.84 ms  (44.6x faster)

Large nested agent payload (110.8 KB, repair_json)
json_repair     █████████████████████████████████████         31.84 ms
json_repair_rs  █                                              0.89 ms  (35.8x faster)

Batch of 500 mixed broken LLM outputs (27.8 KB, loads)
json_repair     █████████████████████                         14.17 ms
json_repair_rs  █                                              0.68 ms  (21.0x faster)
```

### Memory (110.8 KB broken payload, isolated subprocess)

| Mode | `json_repair` Peak Py Heap | `json_repair_rs` Peak Py Heap | Py Heap Reduction | `json_repair` RSS | `json_repair_rs` RSS |
|---|---:|---:|---:|---:|---:|
| `repair_json()` (str) | 656.5 KiB | **111.4 KiB** | **5.9x smaller** | 25.0 MiB | 22.4 MiB |
| `loads()` (obj) | 556.8 KiB | **547.2 KiB** | **1.0x** | 25.0 MiB | 23.4 MiB |

When `return_objects=False` (`repair_json()`), `json_repair_rs` parses and serializes entirely in Rust and returns a single Python `str` — allocating **zero intermediate Python dicts, lists, or strings**.

---

## Upstream Compatibility

Verified directly against [`mangiucugna/json_repair`](https://github.com/mangiucugna/json_repair) (v0.64.10) test suites by aliasing `json_repair` -> `json_repair_rs`:

| Upstream Test Suite | Passed | Notes |
|---|---:|---|
| Core public API (9 test files: `test_json_repair`, `test_parse_array`, `test_parse_comment`, `test_parse_number`, `test_parse_object`, `test_parse_string`, `test_strict_mode`, `test_repair_json_from_file`, `test_repair_json_cli`) | **375 / 375 (100%)** | All non-schema public-API tests pass verbatim |
| Performance & anti-quadratic regressions (`test_performance.py`) | **21 / 21 (100%)** | All latency & O(n) stress thresholds pass (up to 575x under threshold) |
| **Total Core + Performance** | **396 / 396 (100%)** | Exact behavioral parity |

**Intentional scope boundaries:**
- **Optional `schema=` extra:** Upstream's `schema=` parameter requires optional `jsonschema` + `pydantic` dependencies and raises `NotImplementedError` in `json-repair-rs` to keep the package strictly zero-dependency. Invalid combinations (`strict=True` with `schema`, or `schema_repair_mode="salvage"` without `schema`) still raise matching `ValueError` exceptions.
- **Python-internal spy tests:** 2 upstream unit tests monkeypatch private Python `JSONParser` methods to assert internal call counts; `json-repair-rs` runs those fast paths natively in Rust.

---

## Supported Repairs & API

Every public entry point and keyword argument from `json_repair` is supported:

- `repair_json(json_str="", return_objects=False, skip_json_loads=False, logging=False, json_fd=None, chunk_length=0, stream_stable=False, strict=False, **json_dumps_args)`
- `loads(json_str, skip_json_loads=False, logging=False, stream_stable=False, strict=False)`
- `load(fd, skip_json_loads=False, logging=False, chunk_length=0, strict=False)`
- `from_file(filename, skip_json_loads=False, logging=False, chunk_length=0, strict=False)`
- `cli()` — CLI entry points `json_repair` and `json-repair-rs` (`--inline`, `--output`, `--indent`, `--ensure_ascii`, `--skip-json-loads`, `--strict`, stdin/file)

**Repairs handled automatically:**
- Markdown code fences (` ```json ... ``` `) and prose preamble/postamble
- Missing quotes on keys/values, single-quoted strings, smart quotes (`“ ”`, `„ ”`), doubled quotes, unescaped inner quotes, unescaped newlines and control characters
- Missing commas, trailing commas, missing colons, missing opening `{`, truncated/unclosed objects and arrays (including `stream_stable=True`)
- Python literals (`True`, `False`, `None`, tuples), underscored numbers, dangling exponents, arbitrary-precision integers, `NaN`/`Infinity`
- Line and block comments (`//`, `/* ... */`, `#`)
- Multiple top-level JSON values / NDJSON and repeated-object update semantics
- Strict validation mode (`strict=True`) and structured repair action logs (`logging=True`)

---

## Architecture

```text
src/
├── lib.rs         # Public Rust crate API + PyO3 bindings (direct zero-AST fast path + GIL detach)
├── strict.rs      # RFC 8259 + Python-compatible strict JSON parser / raw_decode
├── parser.rs      # O(n) single-pass byte-indexed state-machine repair parser
├── repair.rs      # Top-level repair orchestration, strict checks, and logging
├── serialize.rs   # Pure-Rust JSON serializer matching Python json.dumps formatting
└── value.rs       # Owned JsonValue AST with insertion-ordered JsonObject & BigInt
python/
└── json_repair_rs/
    ├── __init__.py  # 100% drop-in Python surface + CLI
    ├── __main__.py  # `python -m json_repair_rs` entry point
    └── py.typed     # PEP 561 type marker
```

Key design choices:
1. **Zero non-PyO3 Cargo dependencies & `#![forbid(unsafe_code)]`**: Fast compiles, tiny wheels, minimal audit surface. Can also be used directly as a zero-dependency Rust crate (`default-features = false`).
2. **Zero-copy UTF-8 byte cursor + bulk ASCII slice copying**: Scans contiguous printable ASCII runs directly from `&str` without upfront `Vec<char>` allocation.
3. **Guaranteed O(n) linear complexity**: Fixed-slot lookahead caches, binary-searched array quote parity scans, incremental table-row tracking, and zero-copy virtual-brace splitting eliminate quadratic blowups on truncated or adversarial LLM outputs.
4. **Zero double-serialization**: `repair_json()` serializes straight to a pre-sized Rust `String`; `loads()` constructs `PyDict`/`PyList`/`PyString`/`PyInt`/`PyFloat` directly via PyO3 (with a zero-AST direct-to-Python strict fast path on valid JSON); payloads >= 4 KiB release the GIL (`py.detach`).

---

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --lib --features extension-module -- -D warnings
cargo test
maturin develop --release
pytest
python benchmarks/bench.py
```

## License

MIT — see [LICENSE](https://github.com/brixtonpham/json-repair-rs/blob/main/LICENSE).
