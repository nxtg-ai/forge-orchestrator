#!/usr/bin/env bash
# Publish a draft release when it holds exactly the files that were built. Until then it is not public,
# and releases/latest stays on the release before it.
# Usage: publish-release.sh <release id> <tag> <dir with the files>   (needs gh, GH_TOKEN, GITHUB_REPOSITORY)
set -euo pipefail
id=$1 tag=$2 dir=$3
api=repos/$GITHUB_REPOSITORY/releases/$id
answer=$(mktemp); trap 'rm -f "$answer"' EXIT

gh api "$api" > "$answer"
python3 -I - "$answer" "$tag" "$dir" <<'PY'
import hashlib, json, pathlib, sys
release, tag, folder = json.load(open(sys.argv[1])), sys.argv[2], pathlib.Path(sys.argv[3])
wrong = []
if release["tag_name"] != tag:
    wrong.append(f"the release belongs to {release['tag_name']}, not {tag}")
there = {a["name"]: a for a in release["assets"]}
built = {f.name: f for f in folder.iterdir()}
if "install.sh" not in built:
    wrong.append("install.sh was not built")
wrong += [f"{n} is not attached" for n in sorted(built.keys() - there.keys())]
wrong += [f"{n} is attached, but was not built here" for n in sorted(there.keys() - built.keys())]
for name in sorted(built.keys() & there.keys()):
    digest = "sha256:" + hashlib.sha256(built[name].read_bytes()).hexdigest()
    if there[name]["state"] != "uploaded" or there[name]["digest"] != digest:
        wrong.append(f"{name} is attached, but not with the bytes that were built")
for line in wrong:
    print(f"::error::{line}")
print(f"{len(there)} files attached, {len(built)} built, {len(wrong)} problem(s)")
sys.exit(bool(wrong))
PY

gh api -X PATCH "$api" -F draft=false > "$answer"
python3 -I - "$answer" <<'PY'
import json, sys
release = json.load(open(sys.argv[1]))
if release["draft"]:
    sys.exit("::error::GitHub still has this release as a draft")
print("published:", release["html_url"])
PY
