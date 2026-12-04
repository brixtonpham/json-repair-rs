"""Comprehensive drop-in compatibility, strict mode, CLI, and O(n) regression tests."""

from __future__ import annotations

import json
import sys
import time
from io import StringIO
from pathlib import Path

import pytest

import json_repair_rs as json_repair
from json_repair_rs import JSONReturnType, cli, from_file, load, loads, repair_json


# ---------------------------------------------------------------------------
# Drop-in API & core repair behavior
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ('{"name": "John", "age": 30, "city": "New York"}', '{"name": "John", "age": 30, "city": "New York"}'),
        ("{'a': True, 'b': False, 'c': None,}", '{"a": true, "b": false, "c": null}'),
        ('Here is the JSON:\n```json\n{"ok": true, "items": [1, 2, 3,]}\n```\nDone!', '{"ok": true, "items": [1, 2, 3]}'),
        ('{unquoted_key: unquoted_val, num: 42}', '{"unquoted_key": "unquoted_val", "num": 42}'),
        ('{"a": 1, "b": [2, 3', '{"a": 1, "b": [2, 3]}'),
        ('{"text": "she said "hello" to him"}', '{"text": "she said \\"hello\\" to him"}'),
        ('{"line": "first\nsecond\ttab"}', '{"line": "first\\nsecond\\ttab"}'),
        ('{"key": "value" "key2": "value2"}', '{"key": "value", "key2": "value2"}'),
        ('{"missing" "colon"}', '{"missing": "colon"}'),
        ('"a": 1}', '{"a": 1}'),
        ('""', '""'),
        ('"unterminated', ""),
        ("text with no json at all", ""),
        ('{"a": 1 // inline comment\n, /* block */ "b": 2 # hash\n}', '{"a": 1, "b": 2}'),
        ('{"value": 82_461_110}', '{"value": 82461110}'),
        ('{"value": 1_234.5_6}', '{"value": 1234.56}'),
        ('{"key": .25}', '{"key": 0.25}'),
        ('{"key": 1/3}', '{"key": "1/3"}'),
        ('{"key": 1e+10', '{"key": 10000000000.0}'),
        ('{"key": 1e }', '{"key": 1}'),
        ('{"sku": 123_456ABC}', '{"sku": "123_456ABC"}'),
        ("(1, 2, 3)", "[1, 2, 3]"),
        ('{"tuple": (1, 2)}', '{"tuple": [1, 2]}'),
        ('{"a": 1}{"b": 2}', '[{"a": 1}, {"b": 2}]'),
        ('{"a": 1}{"a": 2}', '{"a": 2}'),
        ('{"a": 1}, {"a": 2}', '[{"a": 1}, {"a": 2}]'),
        ('{\\"escaped\\": \\"object\\"}', '{"escaped": "object"}'),
        ('{"a": “smart quotes”}', '{"a": "smart quotes"}'),
        ('{"a": ""doubled""}', '{"a": "doubled"}'),
        ('{"a": 1,,2,"b": 3}', '{"a": 1, "b": 3}'),
    ],
)
def test_repair_json_core_cases(raw: str, expected: str) -> None:
    assert repair_json(raw) == expected
    if expected:
        assert json.loads(repair_json(raw)) == loads(raw)


def test_drop_in_import_surface() -> None:
    assert hasattr(json_repair, "repair_json")
    assert hasattr(json_repair, "loads")
    assert hasattr(json_repair, "load")
    assert hasattr(json_repair, "from_file")
    assert hasattr(json_repair, "cli")
    assert JSONReturnType is not None


def test_formatting_kwargs() -> None:
    assert repair_json("{'test_中国人_ascii':'统一码'}", ensure_ascii=False) == '{"test_中国人_ascii": "统一码"}'
    assert repair_json("{'test_中国人_ascii':'统一码'}", ensure_ascii=True) == r'{"test_\u4e2d\u56fd\u4eba_ascii": "\u7edf\u4e00\u7801"}'
    assert repair_json("{'b': 1, 'a': 2}", sort_keys=True) == '{"a": 2, "b": 1}'
    assert repair_json("{'a': [1, 2]}", indent=2) == '{\n  "a": [\n    1,\n    2\n  ]\n}'
    assert repair_json("{'a': [1, 2]}", separators=(",", ":")) == '{"a":[1,2]}'
    assert repair_json('{"emoji": "😀"}', ensure_ascii=True) == r'{"emoji": "\ud83d\ude00"}'
    assert repair_json('{"emoji": "😀"}', ensure_ascii=False) == '{"emoji": "😀"}'


def test_stream_stable_mode() -> None:
    assert repair_json('{"key": "val\\', stream_stable=False) == '{"key": "val\\\\"}'
    assert repair_json('{"key": "val\\n', stream_stable=False) == '{"key": "val"}'
    assert repair_json('{"key": "val\\', stream_stable=True) == '{"key": "val"}'
    assert repair_json('{"key": "val\\n', stream_stable=True) == '{"key": "val\\n"}'
    assert (
        repair_json('{"key": "val\\n123,`key2:value2', stream_stable=False)
        == '{"key": "val\\n123", "key2": "value2"}'
    )
    assert (
        repair_json('{"key": "val\\n123,`key2:value2`"}', stream_stable=True)
        == '{"key": "val\\n123,`key2:value2`"}'
    )


def test_logging_mode() -> None:
    val, logs = repair_json('{"a": 1}', logging=True)
    assert val == {"a": 1}
    assert logs == []

    val, logs = repair_json('"a": 1}', logging=True)
    assert val == {"a": 1}
    assert any("opening object brace" in entry["text"] for entry in logs)
    assert all("text" in entry and "context" in entry for entry in logs)


def test_bigint_and_special_floats() -> None:
    big = "1234567890123456789012345678901234567890"
    assert loads(f'{{"big": {big}}}') == {"big": int(big)}
    assert repair_json(f'{{"big": {big}}}') == f'{{"big": {big}}}'
    assert loads('{"n": NaN, "i": Infinity, "ni": -Infinity}')["i"] == float("inf")
    assert repair_json('{"i": Infinity}') == '{"i": Infinity}'
    with pytest.raises(ValueError, match="Out of range float"):
        repair_json('{"i": Infinity}', allow_nan=False)


def test_int_max_str_digits_limit() -> None:
    get_limit = getattr(sys, "get_int_max_str_digits", None)
    if get_limit is None or get_limit() == 0:
        pytest.skip("int_max_str_digits not enabled")
    raw = '"a": ' + "1" * (get_limit() + 1) + "}"
    assert loads(raw, logging=True) == ("", [])


def test_recursion_depth_guard() -> None:
    with pytest.raises(ValueError, match="supported parser recursion depth"):
        loads(("[" * 1000) + ("]" * 1000))
    with pytest.raises(ValueError, match="supported parser recursion depth"):
        loads(("{a: [" * 300) + "1" + ("]}" * 300))


# ---------------------------------------------------------------------------
# Strict mode
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("raw", "kwargs", "match"),
    [
        ('"a": 1}', {"strict": True}, "Missing opening object brace"),
        ('{"a":1}{"b":2}', {"strict": True}, "Multiple top-level JSON elements"),
        ('[{"k": 1, "k": 2}]', {"strict": True, "skip_json_loads": True}, "Duplicate key found"),
        ('{"" : "v"}', {"strict": True, "skip_json_loads": True}, "Empty key found"),
        ('{"missing" "colon"}', {"strict": True}, "Missing ':' after key"),
        ('{"k": , "k2": 1}', {"strict": True, "skip_json_loads": True}, "Parsed value is empty"),
        ('{"dangling"}', {"strict": True}, "Parsed object is empty"),
        ('{/* unclosed }', {"strict": True}, "Parsed object is empty"),
        ('{"key": """"}', {"strict": True}, "doubled quotes followed by another quote"),
        ('{"a": 1,, "b": 2}', {"strict": True}, "Consecutive commas"),
        ('[1e+, 2]', {"strict": True}, "Dangling exponent"),
    ],
)
def test_strict_mode_errors(raw: str, kwargs: dict[str, object], match: str) -> None:
    with pytest.raises(ValueError, match=match):
        repair_json(raw, **kwargs)  # type: ignore[arg-type]


# ---------------------------------------------------------------------------
# File / Stream / CLI
# ---------------------------------------------------------------------------


def test_load_and_from_file(tmp_path: Path) -> None:
    raw = "{'hello': 'world', 'n': 42,}"
    assert load(StringIO(raw)) == {"hello": "world", "n": 42}

    f = tmp_path / "broken.json"
    f.write_text(raw, encoding="utf-8")
    assert from_file(f) == {"hello": "world", "n": 42}
    assert from_file(str(f), skip_json_loads=True) == {"hello": "world", "n": 42}


def test_cli_stdout_output_inline_and_stdin(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    src = tmp_path / "in.json"
    out = tmp_path / "out.json"
    src.write_text("{'a': 1, 'b': True,}", encoding="utf-8")

    # stdout
    assert cli([str(src), "--indent", "0"]) == 0
    captured = capsys.readouterr()
    assert json.loads(captured.out) == {"a": 1, "b": True}

    # -o output
    assert cli([str(src), "-o", str(out)]) == 0
    assert json.loads(out.read_text(encoding="utf-8")) == {"a": 1, "b": True}

    # -i inline
    assert cli([str(src), "-i"]) == 0
    assert json.loads(src.read_text(encoding="utf-8")) == {"a": 1, "b": True}

    # stdin
    monkeypatch.setattr(sys, "stdin", StringIO("{'from_stdin': [1, 2,]}"))
    assert cli([]) == 0
    assert json.loads(capsys.readouterr().out) == {"from_stdin": [1, 2]}


# ---------------------------------------------------------------------------
# O(n) Linear-time anti-quadratic regression tests (incl. Issue #245)
# ---------------------------------------------------------------------------


def test_issue_245_linear_time_truncated_llm_tool_call() -> None:
    payload = '{"tool": "write_file", "arguments": {"path": "app.py", "content": "' + "".join(
        f'def fn_{i}(x, y):\\n    msg = \\"hello, world {i}\\"\\n    return {{x: y}}\\n'
        for i in range(1000)
    )
    t0 = time.perf_counter()
    res = loads(payload)
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    assert isinstance(res, dict)
    assert res["tool"] == "write_file"
    assert elapsed_ms < 50.0, f"Expected <50ms, took {elapsed_ms:.2f}ms"


@pytest.mark.parametrize(
    "payload",
    [
        '{"a": "' + ",".join("fragment" for _ in range(5_000)),
        '{"a": "' + ("x," * 10_000) + '" tail',
        '{"a": "' + ("x}" * 5_000) + '" tail',
        '{"a": "' + ("x\\n" * 10_000),
        "[" + ", ".join(f'"he said "hi {i}" to me"' for i in range(2_000)) + "]",
        '{"headers": ["a", "b"], "rows": [["r0", "ok"], "r1", "ok"], '
        + ", ".join(f'["r{i}", "ok"]' for i in range(2, 4_000))
        + "]}",
    ],
    ids=[
        "comma_fragments",
        "comma_tail",
        "brace_tail",
        "escaped_newlines",
        "embedded_quotes",
        "table_rows",
    ],
)
def test_adversarial_inputs_stay_linear(payload: str) -> None:
    t0 = time.perf_counter()
    res = loads(payload, skip_json_loads=True)
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    assert res is not None
    assert elapsed_ms < 100.0, f"Expected <100ms, took {elapsed_ms:.2f}ms"


# ---------------------------------------------------------------------------
# Differential oracle against upstream json_repair (when installed)
# ---------------------------------------------------------------------------


def test_differential_parity_with_upstream() -> None:
    upstream = pytest.importorskip("json_repair")
    cases = [
        '{"a": 1, "b": [2, 3,]}',
        "{'single': 'quoted', 'flag': True, 'none': None}",
        'Sure! Here you go:\n```json\n{"users": [{"id": 1, "name": "Alice"}, {"id": 2, "name": "Bob"}\n```',
        '{"text": "she said "hi" and left", "ok": true}',
        '{"code": "x = [1, 2, 3]\\ny = {\\"a\\": 1}"',
        '{"a": 1, "b": 2} {"c": 3}',
        '{"a": 1} {"a": 2}',
        '{"a": 1,,2,"b": 3}',
        '{"a": 1e+5, "b": 1e-, "c": .5, "d": 1_000}',
        '/* header */\n{"x": 1, // mid\n "y": 2 # tail\n}',
        '"a": 1, "b": [2, 3]}',
        '{\\"k\\": \\"v\\"}',
        '{"items": ["a", "b", "c", "next": 1}',
        '{"rows": [[1, 2], 3, 4], [5, 6]]}',
        "prose before (1, 2, 3)\n(true, false)",
        '{"key": "val\\n123,`key2:value2',
    ]
    for raw in cases:
        assert loads(raw) == upstream.loads(raw), f"loads mismatch on: {raw!r}"
        assert repair_json(raw) == upstream.repair_json(raw), f"repair_json mismatch on: {raw!r}"
        assert repair_json(raw, stream_stable=True) == upstream.repair_json(
            raw, stream_stable=True
        ), f"stream_stable mismatch on: {raw!r}"
