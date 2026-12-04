# Changelog

All notable changes to `json-repair-rs` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-05

### Added

- Pure-Rust (`#![forbid(unsafe_code)]`, zero non-PyO3 Cargo dependencies) drop-in replacement for `json-repair` exposed via PyO3 `abi3-py39` wheels (Python 3.9–3.14).
- Drop-in Python public API (`repair_json`, `loads`, `load`, `from_file`, `cli`, `JSONReturnType`, `py.typed`) and CLI entry points (`json_repair`, `json-repair-rs`, `python -m json_repair_rs`).
- Single-pass O(n) byte-indexed repair parser supporting markdown fences, prose preambles/postambles, unquoted keys/values, smart quotes, doubled/unescaped quotes, trailing/missing commas, missing colons, Python literals, comments (`//`, `/* */`, `#`), `stream_stable=True`, `strict=True`, and `logging=True`.
- Direct Rust-to-Python object construction for `loads()` (including zero-AST strict fast path for valid JSON) and direct Rust string serialization for `repair_json()` with GIL release for payloads >= 4 KiB.
- 396/396 (100%) parity on upstream `mangiucugna/json_repair` v0.64.10 core public-API (375/375) and performance regression (21/21) test suites.
- Cross-platform wheel release workflow covering Linux (`manylinux` and `musllinux`, `x86_64` and `aarch64`), macOS (`arm64` and `x86_64`), Windows (`x64`), and `sdist`.
