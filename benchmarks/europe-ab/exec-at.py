#!/usr/bin/env python3
"""Writes the monotonic clock to FILE, then becomes COMMAND: exec-at.py FILE COMMAND..."""
import os, sys, time

with open(sys.argv[1], "w") as f:
    f.write(f"{time.monotonic()}\n")
os.execvp(sys.argv[2], sys.argv[2:])
