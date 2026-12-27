#!/usr/bin/env bash
# Put install.sh among the files of a release, set to that release, after it has installed from them once.
# Usage: release-installer.sh <tag> <dir with the release archives> [install.sh]
# Writes <dir>/install.sh. Exit 1, and no file, when the installer is wrong or an archive it needs is missing.
set -euo pipefail
tag=$1 dir=$(realpath "$2") src=${3:-install.sh}
repo=https://github.com/nxtg-ai/forge-orchestrator
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
stop() { echo "::error::$1"; exit 1; }
rm -f "$dir/install.sh"

[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || stop "not a release tag: $tag"
[ "$(grep -c '^TAG=' "$src")" = 1 ] || stop "$src needs exactly one line that starts with TAG="
sed "s/^TAG=.*/TAG=\"$tag\"/" "$src" > "$work/install.sh"
sh -n "$work/install.sh"

# The machine here can try one platform. For the others, what the installer downloads must be there.
for platform in linux-x86_64 linux-aarch64 macos-x86_64 macos-aarch64; do
  for file in "forge-$platform.tar.gz" "forge-$platform.tar.gz.sha256"; do
    [ -s "$dir/$file" ] || stop "$file is missing, and install.sh downloads it"
  done
done

# This curl gives the files of this release and nothing else, so an installer that asks for
# another release, or another place, fails here.
mkdir "$work/bin" "$work/home"
cat > "$work/bin/curl" <<'STUB'
#!/usr/bin/env bash
url='' out=''
while [ $# -gt 0 ]; do
  case "$1" in -o) out=$2; shift ;; http*) url=$1 ;; esac
  shift
done
case "$url" in "$FROM"/*/*) ;; "$FROM"/*) [ -n "$out" ] && cp "$DIR/${url##*/}" "$out" && exit 0 ;; esac
echo "not a file of this release: $url" >&2
exit 22
STUB
chmod +x "$work/bin/curl"
env -i HOME="$work/home" PATH="$work/bin:/usr/bin:/bin" DIR="$dir" FROM="$repo/releases/download/$tag" \
  FORGE_NO_CLAUDE_PLUGIN=1 sh "$work/install.sh" || stop "install.sh does not install $tag from these files"
said=$(env -i HOME="$work/home" "$work/home/.local/bin/forge" --version) || stop "the installed forge does not start"
case "$said" in "forge ${tag#v} "*) ;; *) stop "install.sh installed '$said', not $tag" ;; esac

cp "$work/install.sh" "$dir/install.sh"
echo "install.sh installs $said"
