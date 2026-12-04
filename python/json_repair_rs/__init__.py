"""Blazing-fast, zero-dependency Rust drop-in replacement for json-repair."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any, Dict, List, Literal, TextIO, Union, overload

from ._core import _repair_to_object, _repair_to_string, _repair_with_log

JSONReturnType = Union[Dict[str, Any], List[Any], str, float, int, bool, None]

__all__ = ["JSONReturnType", "cli", "from_file", "load", "loads", "repair_json"]

_FAST_DUMPS_KEYS = frozenset({"ensure_ascii", "indent", "separators", "sort_keys", "allow_nan"})
_GET_INT_MAX_STR_DIGITS = getattr(sys, "get_int_max_str_digits", None)


def _get_int_max_str_digits() -> int:
    if _GET_INT_MAX_STR_DIGITS is None:
        return 0
    return int(_GET_INT_MAX_STR_DIGITS())


def _normalize_schema_repair_mode(mode: str) -> Literal["standard", "salvage"]:
    if not isinstance(mode, str):
        raise ValueError("schema_repair_mode must be 'standard' or 'salvage'.")
    if mode not in ("standard", "salvage"):
        raise ValueError("schema_repair_mode must be 'standard' or 'salvage'.")
    return mode  # type: ignore[return-value]


@overload
def repair_json(
    json_str: str = "",
    return_objects: Literal[False] = False,
    skip_json_loads: bool = False,
    logging: Literal[False] = False,
    json_fd: TextIO | None = None,
    chunk_length: int = 0,
    stream_stable: bool = False,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
    **json_dumps_args: Any,
) -> str: ...


@overload
def repair_json(
    json_str: str = "",
    return_objects: Literal[True] = True,
    skip_json_loads: bool = False,
    logging: Literal[False] = False,
    json_fd: TextIO | None = None,
    chunk_length: int = 0,
    stream_stable: bool = False,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
    **json_dumps_args: Any,
) -> JSONReturnType: ...


@overload
def repair_json(
    json_str: str = "",
    return_objects: bool = False,
    skip_json_loads: bool = False,
    logging: Literal[True] = True,
    json_fd: TextIO | None = None,
    chunk_length: int = 0,
    stream_stable: bool = False,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
    **json_dumps_args: Any,
) -> tuple[JSONReturnType, list[dict[str, str]]]: ...


@overload
def repair_json(
    json_str: str = "",
    return_objects: bool = False,
    skip_json_loads: bool = False,
    logging: bool = False,
    json_fd: TextIO | None = None,
    chunk_length: int = 0,
    stream_stable: bool = False,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
    **json_dumps_args: Any,
) -> str | JSONReturnType | tuple[JSONReturnType, list[dict[str, str]]]: ...


def repair_json(
    json_str: str = "",
    return_objects: bool = False,
    skip_json_loads: bool = False,
    logging: bool = False,
    json_fd: TextIO | None = None,
    chunk_length: int = 0,
    stream_stable: bool = False,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
    **json_dumps_args: Any,
) -> JSONReturnType | tuple[JSONReturnType, list[dict[str, str]]]:
    """Repair a malformed JSON string or stream.

    Drop-in compatible with `json_repair.repair_json`.
    """
    mode = _normalize_schema_repair_mode(schema_repair_mode)
    if schema is None and mode == "salvage":
        raise ValueError("schema_repair_mode='salvage' requires schema.")
    if schema is not None and strict:
        raise ValueError("schema and strict cannot be used together.")
    if schema is not None:
        raise NotImplementedError(
            "Schema-guided repair is not built into the core zero-dependency Rust engine."
        )

    _ = chunk_length
    try_valid_json_suffix = True
    if json_fd is not None:
        json_str = json_fd.read()
        try_valid_json_suffix = False

    if not isinstance(json_str, str):
        raise TypeError(f"Expected str for json_str, got {type(json_str).__name__}")

    int_max_digits = _get_int_max_str_digits()

    if logging:
        return _repair_with_log(
            json_str,
            skip_json_loads=skip_json_loads,
            stream_stable=stream_stable,
            strict=strict,
            try_valid_json_suffix=try_valid_json_suffix,
            int_max_str_digits=int_max_digits,
        )

    if return_objects:
        return _repair_to_object(
            json_str,
            skip_json_loads=skip_json_loads,
            stream_stable=stream_stable,
            strict=strict,
            try_valid_json_suffix=try_valid_json_suffix,
            int_max_str_digits=int_max_digits,
        )

    # Fast zero-object Rust serialization path when only standard json.dumps kwargs are used.
    if not json_dumps_args or _FAST_DUMPS_KEYS.issuperset(json_dumps_args):
        ensure_ascii = bool(json_dumps_args.get("ensure_ascii", True))
        sort_keys = bool(json_dumps_args.get("sort_keys", False))
        allow_nan = bool(json_dumps_args.get("allow_nan", True))

        indent_arg = json_dumps_args.get("indent")
        indent_spaces: int | None = None
        indent_str: str | None = None
        if indent_arg is not None:
            if isinstance(indent_arg, bool):
                indent_spaces = int(indent_arg)
            elif isinstance(indent_arg, int):
                indent_spaces = max(indent_arg, 0)
            elif isinstance(indent_arg, str):
                indent_str = indent_arg
            else:
                raise TypeError(f"indent must be int, str, or None, got {type(indent_arg).__name__}")

        item_separator: str | None = None
        key_separator: str | None = None
        separators = json_dumps_args.get("separators")
        if separators is not None:
            item_separator, key_separator = separators

        return _repair_to_string(
            json_str,
            skip_json_loads=skip_json_loads,
            stream_stable=stream_stable,
            strict=strict,
            try_valid_json_suffix=try_valid_json_suffix,
            int_max_str_digits=int_max_digits,
            ensure_ascii=ensure_ascii,
            indent_spaces=indent_spaces,
            indent_str=indent_str,
            item_separator=item_separator,
            key_separator=key_separator,
            sort_keys=sort_keys,
            allow_nan=allow_nan,
        )

    # Fallback for custom json.dumps kwargs (cls, default, skipkeys, check_circular).
    parsed = _repair_to_object(
        json_str,
        skip_json_loads=skip_json_loads,
        stream_stable=stream_stable,
        strict=strict,
        try_valid_json_suffix=try_valid_json_suffix,
        int_max_str_digits=int_max_digits,
    )
    if parsed == "" and skip_json_loads:
        return ""
    if parsed == "":
        try:
            json.loads(json_str)
        except (json.JSONDecodeError, TypeError, ValueError):
            return ""
    return json.dumps(parsed, **json_dumps_args)


def loads(
    json_str: str,
    skip_json_loads: bool = False,
    logging: bool = False,
    stream_stable: bool = False,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
) -> JSONReturnType | tuple[JSONReturnType, list[dict[str, str]]] | str:
    """Repair and decode a JSON string into Python objects (drop-in for `json.loads`)."""
    return repair_json(
        json_str=json_str,
        return_objects=True,
        skip_json_loads=skip_json_loads,
        logging=logging,
        stream_stable=stream_stable,
        strict=strict,
        schema=schema,
        schema_repair_mode=schema_repair_mode,
    )


def load(
    fd: TextIO,
    skip_json_loads: bool = False,
    logging: bool = False,
    chunk_length: int = 0,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
) -> JSONReturnType | tuple[JSONReturnType, list[dict[str, str]]]:
    """Repair and decode JSON from a text file-like stream (drop-in for `json.load`)."""
    return repair_json(
        json_fd=fd,
        chunk_length=chunk_length,
        return_objects=True,
        skip_json_loads=skip_json_loads,
        logging=logging,
        strict=strict,
        schema=schema,
        schema_repair_mode=schema_repair_mode,
    )


def from_file(
    filename: str | Path,
    skip_json_loads: bool = False,
    logging: bool = False,
    chunk_length: int = 0,
    strict: bool = False,
    schema: Any | None = None,
    schema_repair_mode: Literal["standard", "salvage"] = "standard",
) -> JSONReturnType | tuple[JSONReturnType, list[dict[str, str]]]:
    """Repair and decode JSON from a file path."""
    with Path(filename).open(encoding="utf-8") as fd:
        return load(
            fd=fd,
            skip_json_loads=skip_json_loads,
            logging=logging,
            chunk_length=chunk_length,
            strict=strict,
            schema=schema,
            schema_repair_mode=schema_repair_mode,
        )


def cli(inline_args: list[str] | None = None) -> int:
    """Command-line interface for repairing JSON files or stdin."""
    parser = argparse.ArgumentParser(description="Repair and parse JSON files.")
    parser.add_argument(
        "filename",
        nargs="?",
        help="The JSON file to repair (if omitted, reads from stdin)",
    )
    parser.add_argument(
        "-i",
        "--inline",
        action="store_true",
        help="Replace the file inline instead of returning the output to stdout",
    )
    parser.add_argument(
        "-o",
        "--output",
        metavar="TARGET",
        help="If specified, the output will be written to TARGET filename instead of stdout",
    )
    parser.add_argument(
        "--ensure_ascii",
        action="store_true",
        help="Pass ensure_ascii=True to json.dumps()",
    )
    parser.add_argument(
        "--indent",
        type=int,
        default=2,
        help="Number of spaces for indentation (Default 2)",
    )
    parser.add_argument(
        "--skip-json-loads",
        action="store_true",
        help="Skip initial json.loads validation",
    )
    parser.add_argument(
        "--schema",
        metavar="SCHEMA",
        help="Path to a JSON Schema file that guides repairs",
    )
    parser.add_argument(
        "--schema-model",
        metavar="MODEL",
        help="Pydantic v2 model in 'module:ClassName' form that guides repairs",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Raise on duplicate keys, missing separators, empty keys/values, and other unrecoverable structures instead of repairing them",
    )
    parser.add_argument(
        "--schema-repair-mode",
        choices=["standard", "salvage"],
        default="standard",
        help="Schema repair mode: 'standard' (default) or 'salvage'",
    )

    args = parser.parse_args(inline_args)

    if args.inline and not args.filename:
        print("Error: Inline mode requires a filename", file=sys.stderr)
        sys.exit(1)
    if args.inline and args.output:
        print("Error: You cannot pass both --inline and --output", file=sys.stderr)
        sys.exit(1)
    if args.schema and args.schema_model:
        print("Error: You cannot pass both --schema and --schema-model", file=sys.stderr)
        sys.exit(1)
    if args.strict and (args.schema or args.schema_model):
        print("Error: --strict cannot be used with --schema or --schema-model", file=sys.stderr)
        sys.exit(1)
    if args.schema_repair_mode == "salvage" and not (args.schema or args.schema_model):
        print(
            "Error: --schema-repair-mode salvage requires --schema or --schema-model",
            file=sys.stderr,
        )
        sys.exit(1)

    ensure_ascii = args.ensure_ascii

    try:
        if args.filename:
            result = from_file(
                args.filename,
                skip_json_loads=args.skip_json_loads,
                strict=args.strict,
            )
        else:
            data = sys.stdin.read()
            result = loads(
                data,
                skip_json_loads=args.skip_json_loads,
                strict=args.strict,
            )
        if args.inline or args.output:
            with Path(args.output or args.filename).open(mode="w", encoding="utf-8") as fd:
                json.dump(result, fd, indent=args.indent, ensure_ascii=ensure_ascii)
        else:
            print(json.dumps(result, indent=args.indent, ensure_ascii=ensure_ascii))
    except (OSError, TypeError, ValueError) as exc:
        print(f"Error: {exc!s}", file=sys.stderr)
        return 1

    return 0
