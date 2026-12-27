#!/usr/bin/env bash
# The two scripts that put install.sh into a release and make the release public. Offline: the archives
# hold a small stand-in for forge, and `gh` is a stub that keeps the release in a file.
# Usage: bash tests/install/release.sh
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"
ADD=.github/scripts/release-installer.sh PUBLISH=.github/scripts/publish-release.sh WF=.github/workflows/release.yml
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
fail=0
ok()  { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; sed 's/^/       /' "$T/out"; fail=1; }

# files <version the stand-in prints>: a fresh $T/files with the archives of a release
files() {
  rm -rf "$T/files"; mkdir -p "$T/files" "$T/pack"
  printf '#!/bin/sh\necho "forge %s (stage: alpha)"\n' "$1" > "$T/pack/forge"; chmod +x "$T/pack/forge"
  local p
  for p in linux-x86_64 linux-aarch64 macos-x86_64 macos-aarch64; do
    tar czf "$T/files/forge-$p.tar.gz" -C "$T/pack" forge
    (cd "$T/files" && sha256sum "forge-$p.tar.gz" > "forge-$p.tar.gz.sha256")
  done
}
# add <case> <want exit> <want text> <tag> [install.sh]
add() {
  local rc; bash "$ADD" "$4" "$T/files" "${5:-install.sh}" > "$T/out" 2>&1; rc=$?
  if [ "$rc" != "$2" ] || ! grep -qF -- "$3" "$T/out"; then bad "$1 (exit $rc, want $2 with: $3)"
  elif [ "$rc" != 0 ] && [ -e "$T/files/install.sh" ]; then bad "$1: left an install.sh among the files"
  else ok "$1"; fi
}

echo "release-installer.sh"
files 9.9.9
add "sets the installer to the release and installs with it" 0 "install.sh installs forge 9.9.9 (stage: alpha)" v9.9.9
if diff install.sh "$T/files/install.sh" > "$T/out"; [ "$(grep -c '^[<>]' "$T/out")" = 2 ] && grep -qxF '> TAG="v9.9.9"' "$T/out"; then ok "only the TAG line differs from install.sh"
else bad "only the TAG line differs from install.sh"; fi
add "a tag that is none" 1 "not a release tag" 'v9.9.9"; rm -rf x; "'
sed '/^TAG=/d' install.sh > "$T/no-tag.sh"
add "an installer without a TAG line" 1 "exactly one line" v9.9.9 "$T/no-tag.sh"
sed 's|/releases/download/\$TAG/|/releases/download/v1.8.8/|' install.sh > "$T/other.sh"
add "an installer that downloads another release" 1 "does not install v9.9.9" v9.9.9 "$T/other.sh"
sed 's|https://github.com/\$REPO|https://example.com/$REPO|' install.sh > "$T/place.sh"
add "an installer that downloads from another place" 1 "does not install v9.9.9" v9.9.9 "$T/place.sh"
rm "$T/files/forge-macos-aarch64.tar.gz.sha256"
add "a file for another platform is missing" 1 "forge-macos-aarch64.tar.gz.sha256 is missing" v9.9.9
files 9.9.8
add "the archives hold another version" 1 "installed 'forge 9.9.8 (stage: alpha)', not v9.9.9" v9.9.9
files 9.9.9; echo x >> "$T/files/forge-linux-x86_64.tar.gz"; echo x >> "$T/files/forge-linux-aarch64.tar.gz"
add "an archive that does not match its checksum" 1 "does not install v9.9.9" v9.9.9

echo "publish-release.sh"
mkdir "$T/bin"
cat > "$T/bin/gh" <<'STUB'
#!/usr/bin/env bash
[ "$1" = api ] || exit 9
[ "$*" != "api repos/o/r/releases/7" ] || exec cat "$RELEASE"
[ "$*" = "api -X PATCH repos/o/r/releases/7 -F draft=false" ] || { echo "stub gh: $*" >&2; exit 9; }
[ -n "${STAYS_DRAFT:-}" ] || sed -i 's/"draft": true/"draft": false/' "$RELEASE"
cat "$RELEASE"
STUB
chmod +x "$T/bin/gh"
# publish <case> <want exit> <want text> [python that changes the release `r`]
publish() {
  python3 -I - "$T/files" "$T/release.json" "${4:-}" <<'PY'
import hashlib, json, pathlib, sys
r = {"tag_name": "v9.9.9", "draft": True, "html_url": "https://example.com/v9.9.9", "assets": [
    {"name": f.name, "state": "uploaded", "digest": "sha256:" + hashlib.sha256(f.read_bytes()).hexdigest()}
    for f in sorted(pathlib.Path(sys.argv[1]).iterdir())]}
by = {a["name"]: a for a in r["assets"]}
exec(sys.argv[3])
json.dump(r, open(sys.argv[2], "w"))
PY
  local rc draft; PATH="$T/bin:$PATH" RELEASE=$T/release.json GITHUB_REPOSITORY=o/r bash "$PUBLISH" 7 v9.9.9 "$T/files" > "$T/out" 2>&1; rc=$?
  draft=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["draft"])' "$T/release.json")
  if [ "$rc" != "$2" ] || ! grep -qF -- "$3" "$T/out"; then bad "$1 (exit $rc, want $2 with: $3)"
  elif { [ "$rc" = 0 ] && [ "$draft" = True ]; } || { [ "$rc" != 0 ] && [ "$draft" = False ]; }; then bad "$1: exit $rc, but draft is $draft"
  else ok "$1"; fi
}
files 9.9.9; bash "$ADD" v9.9.9 "$T/files" > /dev/null
publish "every file is up" 0 "9 files attached, 9 built, 0 problem(s)"
publish "install.sh is not attached" 1 "::error::install.sh is not attached" 'r["assets"].remove(by["install.sh"])'
publish "install.sh has other bytes" 1 "::error::install.sh is attached, but not with the bytes" 'by["install.sh"]["digest"] = "sha256:0"'
publish "an upload that did not finish" 1 "forge-linux-x86_64.tar.gz is attached, but not with" 'by["forge-linux-x86_64.tar.gz"]["state"] = "starter"'
publish "a file that was not built here" 1 "x.sh is attached, but was not built here" 'r["assets"].append({"name": "x.sh", "state": "uploaded", "digest": "sha256:0"})'
publish "the draft of another tag" 1 "belongs to v9.9.8, not v9.9.9" 'r["tag_name"] = "v9.9.8"'
STAYS_DRAFT=1 publish "GitHub does not publish it" 1 "still has this release as a draft"
rm "$T/files/install.sh"
publish "install.sh was never built" 1 "::error::install.sh was not built"

echo "release.yml"
order=$(tr -d '\r' < "$WF" | grep -nE 'run: bash .github/scripts/(release-installer|publish-release).sh|uses: softprops/|^          draft: true$|^          files: \||^  installer:$' | sed -E 's/^[0-9]+://; s/^ +//; s/@.*//; s/ "\$.*//')
want='run: bash .github/scripts/release-installer.sh
uses: softprops/action-gh-release
draft: true
files: |
run: bash .github/scripts/publish-release.sh
installer:'
printf '%s\n' "$order" > "$T/out"
if [ "$order" = "$want" ]; then ok "adds install.sh, makes a draft, checks and publishes it, then looks at the address"; else bad "the steps of release.yml are not in this order"; fi

[ "$fail" = 0 ] && echo "release: PASS" || echo "release: FAIL"
exit "$fail"
