#!/usr/bin/env bash
# Moved to ops/frontend-publish.sh, which the deploy engine now runs from its
# own install instead of from the deployed commit. Engines installed before
# that change still run this path from the release worktree, so it forwards
# until the VPS engine is refreshed (ops/update-deploy-engine.sh); then
# delete it.
exec "$(dirname "${BASH_SOURCE[0]}")/../../ops/frontend-publish.sh" "$@"
