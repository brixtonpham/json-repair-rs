#!/usr/bin/env python3
"""Reproducible benchmark: upstream `json_repair` vs `json_repair_rs`.

Run with:
    python benchmarks/bench.py
"""

from __future__ import annotations

import gc
import json
import platform
import statistics
import subprocess
import sys
import time
from dataclasses import dataclass
from typing import Any, Callable

import json_repair as upstream
import json_repair_rs as rust


@dataclass
class BenchResult:
    name: str
    payload_desc: str
    upstream_ms: float
    rust_ms: float
    speedup: float


def build_small_llm_tool_call() -> str:
    return (
        "Sure! Here is the tool call you requested:\n"
        "```json\n"
        "{\n"
        "  'tool': 'search_codebase',\n"
        "  'arguments': {\n"
        "    query: 'def parse_json',\n"
        "    max_results: 25,\n"
        "    include_tests: True,\n"
        "    filter: None,\n"
        '    note: "match "exact" symbols",\n'
        "  },\n"
        "}\n"
        "```\n"
    )


def build_issue_245_truncated_tool_call(lines: int = 1000) -> str:
    body = "".join(
        f'line_{i:04d}: def process_record(rec, ctx):\\n'
        f'    label = \\"item_{i}, status=ok\\"\\n'
        f'    return {{"id": {i}, "label": label}}\\n'
        for i in range(lines)
    )
    return '{"tool": "write_file", "arguments": {"path": "src/pipeline.py", "content": "' + body


def build_large_agent_payload(records: int = 250) -> str:
    items = []
    for i in range(records):
        items.append(
            "{\n"
            f"  'id': {i},\n"
            f"  'trace_id': 'tr_{i:06d}',\n"
            f"  'agent': 'planner-v2',\n"
            f"  'ok': {'True' if i % 2 == 0 else 'False'},\n"
            f"  'error': None,\n"
            f'  "summary": "Step {i} called "search_docs" and found {i * 3} matches",\n'
            f"  'metrics': {{'latency_ms': {12.5 + i * 0.25}, 'tokens': {200 + i},}},\n"
            f"  'tags': ['eval', 'agent', 'batch_{i % 10}',],\n"
            "  // trailing comment\n"
            "}"
        )
    return "```json\n{'run_id': 'bench-001', 'records': [\n" + ",\n".join(items) + ",\n],}\n```"


def build_mixed_batch_500() -> list[str]:
    templates = [
        "```json\n{'id': %d, 'status': True, 'next': None,}\n```",
        'Here you go: {"id": %d, "text": "he said "hi %d" to me", "tags": ["a", "b"',
        "{id: %d, score: .95, items: [1, 2, 3,], // comment\n active: True}",
        '"id": %d, "payload": {"k": "v_%d"}}',
        '{"id": %d, "msg": "line1\nline2", "extra": (1, 2, 3)}',
    ]
    out: list[str] = []
    for i in range(500):
        t = templates[i % len(templates)]
        if t.count("%d") == 2:
            out.append(t % (i, i))
        else:
            out.append(t % i)
    return out


def measure_ms(fn: Callable[[], Any], repeats: int, warmup: int = 2) -> float:
    for _ in range(warmup):
        fn()
    gc.collect()
    samples: list[float] = []
    for _ in range(repeats):
        t0 = time.perf_counter()
        fn()
        samples.append((time.perf_counter() - t0) * 1000.0)
    return statistics.median(samples)


def measure_memory_isolated(module_name: str, mode: str, payload: str) -> tuple[float, float]:
    """Measure peak Python heap (tracemalloc KiB) & RSS delta in a fresh subprocess."""
    code = (
        "import importlib, json, resource, sys, tracemalloc\n"
        f"mod = importlib.import_module({module_name!r})\n"
        "payload = sys.stdin.read()\n"
        "tracemalloc.start()\n"
        f"if {mode!r} == 'string':\n"
        "    out = mod.repair_json(payload)\n"
        "else:\n"
        "    out = mod.loads(payload)\n"
        "_, peak_py = tracemalloc.get_traced_memory()\n"
        "tracemalloc.stop()\n"
        "ru = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss\n"
        "# macOS reports bytes, Linux reports KiB\n"
        "rss_kib = ru / 1024.0 if sys.platform == 'darwin' else float(ru)\n"
        "print(json.dumps({'peak_py_kib': peak_py / 1024.0, 'rss_mib': rss_kib / 1024.0, 'len': len(out)}))\n"
    )
    proc = subprocess.run(
        [sys.executable, "-c", code],
        input=payload,
        text=True,
        capture_output=True,
        check=True,
    )
    data = json.loads(proc.stdout)
    return float(data["peak_py_kib"]), float(data["rss_mib"])


def main() -> None:
    small = build_small_llm_tool_call()
    issue_245 = build_issue_245_truncated_tool_call(1000)
    large = build_large_agent_payload(400)
    batch = build_mixed_batch_500()

    # Verify exact output parity across every single benchmark payload before timing!
    assert rust.repair_json(small) == upstream.repair_json(small)
    assert rust.loads(small) == upstream.loads(small)
    assert rust.loads(issue_245) == upstream.loads(issue_245)
    assert rust.repair_json(issue_245) == upstream.repair_json(issue_245)
    assert rust.loads(large) == upstream.loads(large)
    assert rust.repair_json(large) == upstream.repair_json(large)
    for item in batch:
        assert rust.repair_json(item) == upstream.repair_json(item)
        assert rust.loads(item) == upstream.loads(item)

    workloads: list[tuple[str, str, Callable[[], Any], Callable[[], Any], int]] = [
        (
            "Small LLM tool call (`repair_json`)",
            f"{len(small):,} B",
            lambda: [upstream.repair_json(small) for _ in range(200)],
            lambda: [rust.repair_json(small) for _ in range(200)],
            9,
        ),
        (
            "Small LLM tool call (`loads`)",
            f"{len(small):,} B",
            lambda: [upstream.loads(small) for _ in range(200)],
            lambda: [rust.loads(small) for _ in range(200)],
            9,
        ),
        (
            "Issue #245: 1,000-line truncated tool call (`loads`)",
            f"{len(issue_245) / 1024:.1f} KB",
            lambda: upstream.loads(issue_245),
            lambda: rust.loads(issue_245),
            7,
        ),
        (
            "Issue #245: 1,000-line truncated tool call (`repair_json`)",
            f"{len(issue_245) / 1024:.1f} KB",
            lambda: upstream.repair_json(issue_245),
            lambda: rust.repair_json(issue_245),
            7,
        ),
        (
            "Large nested agent payload (`repair_json`)",
            f"{len(large) / 1024:.1f} KB",
            lambda: upstream.repair_json(large),
            lambda: rust.repair_json(large),
            7,
        ),
        (
            "Large nested agent payload (`loads`)",
            f"{len(large) / 1024:.1f} KB",
            lambda: upstream.loads(large),
            lambda: rust.loads(large),
            7,
        ),
        (
            "Batch of 500 mixed broken LLM outputs (`repair_json`)",
            f"{sum(len(x) for x in batch) / 1024:.1f} KB",
            lambda: [upstream.repair_json(x) for x in batch],
            lambda: [rust.repair_json(x) for x in batch],
            7,
        ),
        (
            "Batch of 500 mixed broken LLM outputs (`loads`)",
            f"{sum(len(x) for x in batch) / 1024:.1f} KB",
            lambda: [upstream.loads(x) for x in batch],
            lambda: [rust.loads(x) for x in batch],
            7,
        ),
    ]

    results: list[BenchResult] = []
    for name, desc, up_fn, rs_fn, repeats in workloads:
        up_ms = measure_ms(up_fn, repeats=repeats)
        rs_ms = measure_ms(rs_fn, repeats=repeats)
        # Normalize per-call for the 200x small loop
        if "Small LLM" in name:
            up_ms /= 200.0
            rs_ms /= 200.0
        results.append(BenchResult(name, desc, up_ms, rs_ms, up_ms / rs_ms))

    # Peak Python heap memory & RSS on the large 100 KB+ payload
    up_str_py, up_str_rss = measure_memory_isolated("json_repair", "string", large)
    rs_str_py, rs_str_rss = measure_memory_isolated("json_repair_rs", "string", large)
    up_obj_py, up_obj_rss = measure_memory_isolated("json_repair", "object", large)
    rs_obj_py, rs_obj_rss = measure_memory_isolated("json_repair_rs", "object", large)

    print(
        f"Environment: Python {platform.python_version()} | "
        f"{platform.system()} {platform.machine()} | "
        f"json_repair vs json_repair_rs (release)\n"
    )
    print("| Workload | Input Size | `json_repair` (Python) | `json_repair_rs` (Rust) | Speedup |")
    print("|---|---:|---:|---:|---:|")
    for r in results:
        up_s = f"{r.upstream_ms * 1000:.1f} us" if r.upstream_ms < 1.0 else f"{r.upstream_ms:.2f} ms"
        rs_s = f"{r.rust_ms * 1000:.1f} us" if r.rust_ms < 1.0 else f"{r.rust_ms:.2f} ms"
        print(f"| {r.name} | {r.payload_desc} | {up_s} | **{rs_s}** | **{r.speedup:.1f}x** |")

    print("\nMemory (100+ KB broken payload, isolated subprocess):")
    print("| Mode | `json_repair` Peak Py Heap | `json_repair_rs` Peak Py Heap | Py Heap Reduction | `json_repair` RSS | `json_repair_rs` RSS |")
    print("|---|---:|---:|---:|---:|---:|")
    print(
        f"| `repair_json()` (str) | {up_str_py:,.1f} KiB | **{rs_str_py:,.1f} KiB** | "
        f"**{up_str_py / max(rs_str_py, 0.1):.1f}x smaller** | {up_str_rss:.1f} MiB | {rs_str_rss:.1f} MiB |"
    )
    print(
        f"| `loads()` (obj) | {up_obj_py:,.1f} KiB | **{rs_obj_py:,.1f} KiB** | "
        f"**{up_obj_py / max(rs_obj_py, 0.1):.1f}x smaller** | {up_obj_rss:.1f} MiB | {rs_obj_rss:.1f} MiB |"
    )


if __name__ == "__main__":
    main()
