#!/usr/bin/env python3
"""DCO check: every commit in a pull request carries a Developer Certificate of Origin sign-off.

Reads one JSON object per line on stdin, as `gh api --paginate repos/O/R/pulls/N/commits
--jq '.[] | @json'` prints them (the GitHub "list commits on a pull request" shape: `sha`,
`commit.message`, `parents`). A commit passes when its message has a line
`Signed-off-by: Name <email>`, which is what `git commit -s` adds. Merge commits (two or more
parents) are skipped: they carry no new authorship.

Exit 0 when every commit is signed off, 1 when any is not (each one is listed), 2 on bad input.
See https://developercertificate.org and CONTRIBUTING.md.
"""
import json
import re
import sys

SIGNOFF = re.compile(r"^Signed-off-by: \S.* <[^<>@\s]+@[^<>\s]+>\s*$", re.MULTILINE)


def main() -> int:
    commits = []
    for n, line in enumerate(sys.stdin, 1):
        line = line.strip()
        if not line:
            continue
        try:
            commits.append(json.loads(line))
        except json.JSONDecodeError as e:
            print(f"::error::dco-check: line {n} is not JSON: {e}")
            return 2
    if not commits:
        print("::error::dco-check: no commits read; refusing to pass an empty list")
        return 2
    missing = []
    for c in commits:
        if len(c.get("parents") or []) > 1:
            continue
        message = (c.get("commit") or {}).get("message", "")
        if not SIGNOFF.search(message):
            subject = message.splitlines()[0] if message else ""
            missing.append(f"{c.get('sha', '?')[:12]}  {subject}")
    if missing:
        print(f"::error::{len(missing)} commit(s) have no 'Signed-off-by:' line (DCO):")
        for m in missing:
            print(f"  {m}")
        print("Sign them off with `git commit -s` (for existing commits: "
              "`git rebase --signoff origin/main`, then push). See CONTRIBUTING.md.")
        return 1
    print(f"dco-check: ok ({len(commits)} commit(s) read, all non-merge commits signed off)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
