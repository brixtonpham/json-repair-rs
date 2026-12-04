"""Entry point for `python -m json_repair_rs`."""

import sys

from . import cli

if __name__ == "__main__":
    sys.exit(cli())
