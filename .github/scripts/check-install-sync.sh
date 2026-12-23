#!/usr/bin/env bash
# The script served at https://forge.nxtg.ai/install.sh must be install.sh on main.
# After a release main moves first and the site is re-synced by hand, so for a while the site serves
# the version before it (#129). That is allowed for GRACE_HOURS, counted from the commit that
# replaced the served version. A second release does not restart the clock.
#   same bytes                                        -> exit 0
#   an earlier version, replaced <= GRACE_HOURS ago   -> exit 0 with a notice
#   an earlier version, replaced longer ago           -> exit 1
#   bytes that install.sh on main never had           -> exit 1 at once
# Usage: check-install-sync.sh <served-file>   (run in a full clone, on main)
set -euo pipefail
GRACE_HOURS=${GRACE_HOURS:-12}
served_file=$1

if [ "$(git rev-parse --is-shallow-repository)" != false ]; then
  echo "::error::this check reads the history of install.sh; check out with fetch-depth: 0"
  exit 1
fi

served=$(git hash-object --no-filters "$served_file")
current=$(git rev-parse HEAD:install.sh)
echo "main   $current"
echo "served $served"
if [ "$served" = "$current" ]; then
  echo "forge.nxtg.ai serves install.sh from main"
  exit 0
fi
git show HEAD:install.sh | diff - "$served_file" || true

# Newest first: when a commit has the served bytes, the commit read just before it replaced them.
replaced_by=
while read -r commit; do
  if [ "$(git rev-parse -q --verify "$commit:install.sh" || true)" = "$served" ]; then
    age=$(( $(date +%s) - $(git show -s --format=%ct "$replaced_by") ))
    behind="forge.nxtg.ai/install.sh is behind main: ${replaced_by:0:7} replaced it $((age / 3600))h $((age % 3600 / 60))m ago"
    if [ "$age" -le $((GRACE_HOURS * 3600)) ]; then
      echo "::notice::$behind (allowed for ${GRACE_HOURS}h after a release)"
      exit 0
    fi
    echo "::error::$behind (limit ${GRACE_HOURS}h). Re-sync the site."
    exit 1
  fi
  replaced_by=$commit
done < <(git log --first-parent --format=%H -- install.sh)

echo "::error::forge.nxtg.ai/install.sh is not any version of install.sh that main has had"
exit 1
