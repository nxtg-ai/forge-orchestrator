#!/bin/sh
# Forge Orchestrator Installer
# Usage: curl -fsSL https://forge.nxtg.ai/install.sh | sh

set -e

REPO="nxtg-ai/forge-orchestrator"
# The release this installer installs: the pinned, tested one, never the newest one
# (paired with forge-plugin v3.14.0).
TAG="v1.10.0"
BINARY_NAME="forge"
INSTALL_DIR="${FORGE_INSTALL_DIR:-$HOME/.local/bin}"

# Detect platform
OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Linux)  PLATFORM="linux" ;;
  Darwin) PLATFORM="macos" ;;
  *)
    echo "Error: Unsupported OS: $OS"
    echo "For Windows, download from: https://github.com/$REPO/releases/tag/$TAG"
    exit 1
    ;;
esac

case "$ARCH" in
  x86_64|amd64)  ARCH="x86_64" ;;
  aarch64|arm64) ARCH="aarch64" ;;
  *)
    echo "Error: Unsupported architecture: $ARCH"
    exit 1
    ;;
esac

ARCHIVE="forge-${PLATFORM}-${ARCH}.tar.gz"

VERSION="${TAG#v}"
echo "Installing Forge v${VERSION} (${PLATFORM}/${ARCH})..."

# Download
URL="https://github.com/$REPO/releases/download/$TAG/$ARCHIVE"
TMPDIR=$(mktemp -d)
CANDIDATE=""
trap 'rm -rf "$TMPDIR"; [ -z "$CANDIDATE" ] || rm -f "$CANDIDATE"' EXIT

echo "Downloading $URL..."
curl -fsSL "$URL" -o "$TMPDIR/$ARCHIVE"

# Verify the checksum. The installer fails closed: if the .sha256 cannot be fetched, or no SHA-256
# tool is present, it stops and installs nothing rather than install an archive it did not check.
SHAURL="${URL}.sha256"
if ! curl -fsSL "$SHAURL" -o "$TMPDIR/$ARCHIVE.sha256"; then
  echo "Error: could not download the checksum file $SHAURL" >&2
  echo "Forge was not installed: the installer does not install an archive it cannot verify." >&2
  exit 1
fi
if command -v shasum >/dev/null 2>&1; then
  SHA_CHECK="shasum -a 256 -c"
elif command -v sha256sum >/dev/null 2>&1; then
  SHA_CHECK="sha256sum -c"
else
  echo "Error: no SHA-256 tool found (shasum or sha256sum), so the download cannot be verified." >&2
  echo "Forge was not installed. Install one of them (sha256sum is in coreutils) and run the installer again." >&2
  exit 1
fi
echo "Verifying checksum..."
cd "$TMPDIR"
$SHA_CHECK "$ARCHIVE.sha256"
cd - >/dev/null

# Extract
echo "Extracting..."
tar xzf "$TMPDIR/$ARCHIVE" -C "$TMPDIR"

# Install
mkdir -p "$INSTALL_DIR"
NEW="$INSTALL_DIR/$BINARY_NAME"
# Try the new file beside the old one first: a forge that works is not replaced by one that does not
# start. Not in the temp folder, where programs may not be allowed to run.
CANDIDATE="$INSTALL_DIR/.$BINARY_NAME.new.$$"
mv "$TMPDIR/$BINARY_NAME" "$CANDIDATE"
chmod +x "$CANDIDATE"
if ! INSTALLED_VERSION=$("$CANDIDATE" --version 2>&1 </dev/null); then
  echo "Error: the downloaded forge does not start: $INSTALLED_VERSION" >&2
  if [ -e "$NEW" ]; then
    echo "Nothing was changed. The forge you had is still there: $NEW" >&2
  else
    echo "Forge was not installed." >&2
  fi
  exit 1
fi
mv -f "$CANDIDATE" "$NEW"
CANDIDATE=""

echo ""
echo "Forge v${VERSION} installed to: $INSTALL_DIR/$BINARY_NAME"

# Make forge resolvable in new shells (the rustup/uv approach): add one guarded PATH line to the
# shell startup files. Opt out with FORGE_NO_MODIFY_PATH=1. Re-running adds nothing twice.
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    if [ -n "${FORGE_NO_MODIFY_PATH:-}" ]; then
      echo ""
      echo "NOTE: $INSTALL_DIR is not in your PATH (FORGE_NO_MODIFY_PATH is set, so no shell file was changed)."
      echo "Add it with:  export PATH=\"$INSTALL_DIR:\$PATH\""
    else
      PATH_LINE="case \":\$PATH:\" in *\":$INSTALL_DIR:\"*) ;; *) export PATH=\"$INSTALL_DIR:\$PATH\" ;; esac  # added by forge installer"
      # ~/.profile: login shells (created if missing). bash reads ~/.bash_profile or ~/.bash_login
      # instead when one exists, so those get the line too. ~/.bashrc: interactive bash.
      # ~/.zshenv: every zsh.
      RC_FILES="$HOME/.profile"
      for f in "$HOME/.bash_profile" "$HOME/.bash_login"; do
        [ -f "$f" ] && RC_FILES="$RC_FILES $f"
      done
      if [ -f "$HOME/.bashrc" ] || command -v bash >/dev/null 2>&1; then
        RC_FILES="$RC_FILES $HOME/.bashrc"
      fi
      if [ -f "$HOME/.zshenv" ] || [ -f "$HOME/.zshrc" ] || command -v zsh >/dev/null 2>&1; then
        RC_FILES="$RC_FILES $HOME/.zshenv"
      fi
      UPDATED=""
      for f in $RC_FILES; do
        if [ -f "$f" ] && grep -qF "# added by forge installer" "$f"; then
          continue
        fi
        printf '\n%s\n' "$PATH_LINE" >> "$f" && UPDATED="$UPDATED $f"
      done
      echo ""
      if [ -n "$UPDATED" ]; then
        echo "Added $INSTALL_DIR to your PATH in:$UPDATED"
      else
        echo "$INSTALL_DIR is already added to your PATH in your shell startup files."
      fi
      echo "Open a new terminal, or run this to use forge now:"
      echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
      if [ "$(basename "${SHELL:-sh}")" = fish ]; then
        echo "fish users: fish_add_path $INSTALL_DIR"
      fi
    fi
    ;;
esac

# This is the file the script has just written, not whichever forge the shell finds.
echo ""
echo "Verified: $INSTALLED_VERSION ($NEW)"

# Another program called forge that the shell would start instead. It is only named, never changed.
FIRST=$(command -v "$BINARY_NAME" 2>/dev/null || true)
if [ -n "$FIRST" ] && ! [ "$FIRST" -ef "$NEW" ]; then
  FIRST_VERSION=$("$FIRST" --version 2>/dev/null </dev/null | head -n 1) || true
  echo ""
  echo "WARNING: 'forge' starts another file here: $FIRST (${FIRST_VERSION:-version unknown})."
  echo "To start the one just installed, put its folder first in your PATH:"
  echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
  echo "If a new terminal still starts the other one, put that line at the end of your shell startup file,"
  echo "or remove $FIRST if you do not need it. An AI tool that has that path in its settings keeps using it."
fi
echo ""
echo "Get started:"
echo "  cd your-project"
echo "  forge init"
echo "  forge plan --generate"
echo "  forge status"

# Claude Code: the companion plugin nxtg-forge-orchestrator registers forge's MCP server
# (orchestrator-mcp). Everything goes through the claude CLI; this script writes no Claude config
# by any other path, and prints one line per change. Opt out with FORGE_NO_CLAUDE_PLUGIN=1.
MKT_SOURCE="nxtg-ai/forge-plugin"
MKT="nxtg-forge"
MAIN_PLUGIN="nxtg-forge@$MKT"
COMPANION="nxtg-forge-orchestrator@$MKT"
claude_manual() {
  echo "  claude plugin marketplace add $MKT_SOURCE"
  echo "  claude plugin marketplace update $MKT"
  echo "  claude plugin update $MAIN_PLUGIN   # only if nxtg-forge is already installed"
  echo "  claude plugin install $COMPANION"
}
# claude_step <what it changes> <claude args...>: one line per step; on failure, its last output line.
# No -y: both plugins are git-subdir installs, and the CLI needs -y only to accept a
# marketplace-declared command, which an installer should not accept for the user.
claude_step() {
  what=$1; shift
  if step_out=$(claude "$@" </dev/null 2>&1); then
    echo "  - $what"
  else
    echo "  - FAILED: $what ($(printf '%s\n' "$step_out" | tail -1))"
    return 1
  fi
}
echo ""
if [ -n "${FORGE_NO_CLAUDE_PLUGIN:-}" ]; then
  echo "Claude Code plugin skipped (FORGE_NO_CLAUDE_PLUGIN is set). To add forge's MCP tools later, run:"
  claude_manual
elif ! command -v claude >/dev/null 2>&1; then
  echo "Claude Code not found. To use forge's MCP tools in Claude Code, install it, then run:"
  claude_manual
else
  echo "Adding forge's MCP tools to Claude Code:"
  # Gather current state so we can report "already" when nothing changes.
  has_companion=""
  has_main=""

  if claude_step "marketplace $MKT added ($MKT_SOURCE; no change if already there)" plugin marketplace add "$MKT_SOURCE" &&
    claude_step "marketplace $MKT refreshed" plugin marketplace update "$MKT" &&
    { installed=$(claude plugin list --json </dev/null 2>/dev/null) ||
      { echo "  - FAILED: listing installed Claude Code plugins"; false; }; } &&
    {
      { printf '%s' "$installed" | grep -q "\"id\": *\"$COMPANION\"" && has_companion=1; } || true
      { printf '%s' "$installed" | grep -q "\"id\": *\"$MAIN_PLUGIN\"" && has_main=1; } || true
      # An older nxtg-forge still registers its own orchestrator-mcp; update it so the companion's
      # copy is the only one.
      if [ -n "$has_main" ]; then
        claude_step "plugin $MAIN_PLUGIN updated" plugin update "$MAIN_PLUGIN"
      fi
    } &&
    {
      if [ -n "$has_companion" ]; then
        claude_step "plugin $COMPANION updated" plugin update "$COMPANION"
      else
        claude_step "plugin $COMPANION installed" plugin install "$COMPANION"
      fi
    }; then
    echo "Claude Code: forge's MCP tools load in new sessions (restart any open session)."
  else
    echo "Forge itself is installed. To finish adding its MCP tools to Claude Code, run:"
    claude_manual
  fi
fi
