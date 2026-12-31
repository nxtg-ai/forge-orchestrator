#!/usr/bin/env bash
# Is a task that a tool was refused ever called completed? Runs forge with the real Claude Code, Codex and
# Antigravity (agy) in one container without a network. Only the models behind them are played
# (models.py), the keys are made up, and no program of the three is started outside the container.
# A stand-in for a tool cannot show how the tool ends after a refusal, so this is not part of `cargo test`.
# Run it for each new version of a tool, and after a change in src/adapters/ending.rs.
#
# Usage: bash tests/refused/check.sh [part of a case name]
# Env: FORGE_BIN (default target/debug/forge), TOOLS (cache, default target/refused-tools).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
FORGE_BIN=${FORGE_BIN:-$ROOT/target/debug/forge}
TOOLS=${TOOLS:-$ROOT/target/refused-tools}
IMAGE=forge-refused-tools
[ -x "$FORGE_BIN" ] || (cd "$ROOT" && cargo build --locked --quiet)
mkdir -p "$TOOLS"
if [ ! -x "$TOOLS/agy" ]; then # the version of today, checked against the sum its maker names
  AGY=https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json
  curl -fsSL "$AGY" -o "$TOOLS/agy.json"
  value() { python3 -Ic 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$TOOLS/agy.json" "$1"; }
  curl -fsSL "$(value url)" -o "$TOOLS/agy.tar.gz"
  echo "$(value sha512)  $TOOLS/agy.tar.gz" | sha512sum -c --quiet
  tar -xzf "$TOOLS/agy.tar.gz" -C "$TOOLS" antigravity
  mv "$TOOLS/antigravity" "$TOOLS/agy"; rm "$TOOLS/agy.tar.gz"
fi
docker image inspect "$IMAGE" > /dev/null 2>&1 || docker build -q -t "$IMAGE" - <<'D'
FROM node:22-slim
RUN apt-get -qq update && apt-get -qq install -y --no-install-recommends git tmux python3 procps ca-certificates > /dev/null
RUN npm install --global --silent @anthropic-ai/claude-code @openai/codex
D
# Codex builds a sandbox of its own, which the default profiles of Docker do not allow.
docker run --rm --network none --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
  -e ONLY="${1:-}" -v "$ROOT/tests/refused:/t:ro" -v "$TOOLS/agy:/tools/agy:ro" \
  -v "$FORGE_BIN:/tools/forge:ro" "$IMAGE" bash /t/in_container.sh
