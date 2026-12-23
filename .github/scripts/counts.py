#!/usr/bin/env python3
"""Count what forge-orchestrator ships. This is the one place that counts.

Each GitHub release carries the output as the asset counts.json, so the website never types a number
by hand. The README check reads the same measurement.

  counts.py --archive forge-linux-x86_64.tar.gz --test-list tests.txt   print counts.json (release.yml)
  counts.py --forge target/debug/forge --test-list tests.txt --check    check the docs (ci.yml)

mcp_tools     what the running server answers to tools/list
tests         the `<name>: test` lines of `cargo test -- --list`
binary_bytes  the size of the forge binary in the release archive; only with --archive

Every value is measured. One that cannot be measured is left out with a warning on stderr: never
guessed, never 0. --check exits 1 with one line per wrong number, naming the right one.
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

# Files that state this repo's own numbers.
DOCS = ("README.md", "CLAUDE.md", "docs/HUMAN-GUIDE.md", "docs/canonical-positioning.md")
STATED = {
    "mcp_tools": (r"\b(\d+) (?:MCP )?tools\b", r"\bMCP tools\W+(\d+)\b"),
    "tests": (r"\b(\d[\d,]*) (?:(?:unit|integration|automated|passing) )?tests\b",),
}


def mcp_tools(forge):
    """Ask the server itself, in an empty project with an empty HOME."""
    messages = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize",
         "params": {"protocolVersion": "2024-11-05", "capabilities": {},
                    "clientInfo": {"name": "counts", "version": "1"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
    ]
    with tempfile.TemporaryDirectory() as home:
        out = subprocess.run([forge, "mcp"], input="".join(json.dumps(m) + "\n" for m in messages),
                             capture_output=True, text=True, timeout=30, cwd=home,
                             env={"HOME": home, "PATH": os.environ["PATH"]}).stdout
    replies = [json.loads(line) for line in out.splitlines() if line.strip()]
    return len(next(r for r in replies if r.get("id") == 2)["result"]["tools"])


def listed_tests(path):
    with open(path, encoding="utf-8") as f:
        return sum(1 for line in f if line.rstrip().endswith(": test"))


def attempt(name, measure):
    try:
        n = measure()
        if n > 0:
            return n
        why = "measured 0"
    except Exception as e:  # any failure means "not measured", and it is reported
        why = f"{type(e).__name__}: {e}"
    print(f"::warning::counts: {name} left out ({why})", file=sys.stderr)
    return None


def measure(forge, test_list, released):
    found = {"mcp_tools": attempt("mcp_tools", lambda: mcp_tools(forge))}
    if test_list:
        found["tests"] = attempt("tests", lambda: listed_tests(test_list))
    if released:
        found["binary_bytes"] = attempt("binary_bytes", lambda: os.path.getsize(forge))
    version = subprocess.run([forge, "--version"], capture_output=True, text=True, check=True).stdout
    return {"schema": "nxtg-forge-counts.v1", "product": "forge-orchestrator",
            "version": version.split()[1],
            "counts": {k: v for k, v in found.items() if v is not None}}


def check(counts, files):
    wrong = seen = 0
    for path in files:
        with open(path, encoding="utf-8") as f:
            for number, line in enumerate(f, 1):
                for name, patterns in STATED.items():
                    for m in (m for p in patterns for m in re.finditer(p, line, re.IGNORECASE)):
                        seen += 1
                        said = int(m.group(1).replace(",", ""))
                        if name not in counts:
                            print(f"RED  {path}:{number} says {said} for {name}, which was not measured")
                            wrong += 1
                        elif said != counts[name]:
                            print(f"RED  {path}:{number} says {said} for {name}; the right number is {counts[name]}")
                            wrong += 1
    if not seen:
        print("RED  the docs state none of these numbers, so this check reads nothing")
        return 1
    print(f"counts: {seen} stated number(s), {wrong} wrong; measured {json.dumps(counts)}")
    return 1 if wrong else 0


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    source = p.add_mutually_exclusive_group(required=True)
    source.add_argument("--forge", help="a forge binary")
    source.add_argument("--archive", help="the released archive that holds the forge binary")
    p.add_argument("--test-list", help="output of cargo test -- --list")
    p.add_argument("--check", nargs="*", metavar="FILE", help="check these files (default: the docs)")
    a = p.parse_args()
    with tempfile.TemporaryDirectory() as unpacked:
        forge = a.forge
        if a.archive:
            shutil.unpack_archive(a.archive, unpacked)
            forge = os.path.join(unpacked, "forge")
        result = measure(os.path.abspath(forge), a.test_list, bool(a.archive))
    if a.check is None:
        print(json.dumps(result, indent=2))
        return 0
    return check(result["counts"], a.check or DOCS)


if __name__ == "__main__":
    sys.exit(main())
