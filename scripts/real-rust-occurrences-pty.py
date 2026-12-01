#!/usr/bin/env python3
"""Optional regression using the real rust-analyzer and Cargo on PATH."""
import sys

from lsp_occurrences import run

run(sys.argv[1])
print("real rust-analyzer occurrence cycles passed")
