#!/bin/sh
# install.sh checks the forge it has just written, and names another forge that would start instead.
# Offline: a stub curl serves a fixture archive. Every case runs the installer in an empty HOME.
# Usage: sh tests/install/path.sh [path/to/install.sh]   (default: ./install.sh)
set -u
INSTALL_SH=$(cd "$(dirname "${1:-install.sh}")" && pwd)/$(basename "${1:-install.sh}")
fail=0
ok()  { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; fail=1; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/stub" "$WORK/old" "$WORK/pkg"

# STUB_FORGE=broken serves a forge that does not start.
cat > "$WORK/stub/curl" <<STUBEOF
#!/bin/sh
out="" url=""
while [ \$# -gt 0 ]; do
  case "\$1" in -o) out=\$2; shift 2 ;; -*) shift ;; *) url=\$1; shift ;; esac
done
cd "$WORK/pkg" || exit 1
case "\$url" in
  *.sha256) sum=\$( (sha256sum archive || shasum -a 256 archive) 2>/dev/null | cut -d' ' -f1)
            name=\$(basename "\$url" .sha256); printf '%s  %s\n' "\$sum" "\$name" > "\$out" ;;
  *) if [ "\${STUB_FORGE:-ok}" = ok ]; then printf '#!/bin/sh\necho "forge new"\n' > forge
     else printf '#!/bin/sh\necho "cannot start here" >&2; exit 127\n' > forge; fi
     chmod +x forge; tar czf archive forge; cp archive "\$out" ;;
esac
STUBEOF
printf '#!/bin/sh\necho "forge old"\n' > "$WORK/old/forge"
chmod +x "$WORK/stub/curl" "$WORK/old/forge"

# run <case> <folders in PATH, before /usr/bin> [VAR=value...] -> $home $out $rc.  HOME is @ there.
run() {
  name=$1; home=$(mktemp -d "$WORK/home.XXXXXX"); path=$(printf '%s' "$2" | sed "s|@|$home|g"); shift 2
  out=$(env -i HOME="$home" PATH="$WORK/stub:${path:+$path:}/usr/bin:/bin" FORGE_NO_CLAUDE_PLUGIN=1 "$@" sh "$INSTALL_SH" 2>&1)
  rc=$?
  echo "== $name rc=$rc"
}
says()     { printf '%s\n' "$out" | grep -qF -- "$1" && ok "says: $1" || bad "missing: $1"; }
silent()   { printf '%s\n' "$out" | grep -qF -- "$1" && bad "says: $1" || ok "does not say: $1"; }
verified() { [ "$rc" = 0 ] && ok "exit 0" || bad "exit $rc"; says "Verified: forge new ($home/.local/bin/forge)"; }

for case in "another forge first|$WORK/old:@/.local/bin" "another forge, own folder not in PATH|$WORK/old"; do
  run "${case%%|*}" "${case#*|}"
  verified
  says "'forge' starts another file here: $WORK/old/forge (forge old)"
  says "export PATH=\"$home/.local/bin:\$PATH\""
  [ "$("$WORK/old/forge")" = "forge old" ] && ok "the other forge is untouched" || bad "the other forge changed"
done

for case in "own folder first|@/.local/bin:$WORK/old" "no other forge|"; do
  run "${case%%|*}" "${case#*|}"
  verified
  silent "another file"
done

# The same file through a link is not another forge.
mkdir -p "$WORK/link"
ln -s "$WORK/target/forge" "$WORK/link/forge"
run "a link to the new forge" "$WORK/link" FORGE_INSTALL_DIR="$WORK/target"
silent "another file"

run "a forge that does not start" "" STUB_FORGE=broken
[ "$rc" != 0 ] && ok "exits non-zero" || bad "exits 0"
says "does not start: cannot start here"
[ -e "$home/.local/bin/forge" ] && bad "it was installed" || ok "nothing is installed"
[ -e "$home/.profile" ] && bad "PATH was changed" || ok "PATH is as before"

# An upgrade that does not start leaves the forge that works in place, and nothing beside it.
mkdir -p "$WORK/mine"
printf '#!/bin/sh\necho "forge mine"\n' > "$WORK/mine/forge"
chmod +x "$WORK/mine/forge"
run "an upgrade that does not start" "$WORK/mine" STUB_FORGE=broken FORGE_INSTALL_DIR="$WORK/mine"
[ "$rc" != 0 ] && ok "exits non-zero" || bad "exits 0"
says "The forge you had is still there: $WORK/mine/forge"
[ "$("$WORK/mine/forge")" = "forge mine" ] && ok "the old forge still works" || bad "the old forge is gone"
[ "$(ls -A "$WORK/mine")" = forge ] && ok "nothing is left beside it" || bad "left: $(ls -A "$WORK/mine")"
run "an upgrade that starts" "$WORK/mine" FORGE_INSTALL_DIR="$WORK/mine"
[ "$("$WORK/mine/forge")" = "forge new" ] && ok "the new forge is in its place" || bad "still the old one"

[ "$fail" = 0 ] && echo "path: PASS" || echo "path: FAIL"
exit "$fail"
