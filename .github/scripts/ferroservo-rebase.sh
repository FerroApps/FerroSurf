#!/usr/bin/env bash
# Rebases the `ferrosurf` branch of FerroApps/FerroServo (our patches, e.g. Media Source
# Extensions, on top of upstream Servo) onto a newer servo/servo commit, tags the result and
# pushes it. FerroSurf then pins that commit with servo-bump.sh.
#
#   .github/scripts/ferroservo-rebase.sh            # onto the latest servo/servo `main`
#   .github/scripts/ferroservo-rebase.sh <sha>      # onto a specific upstream commit
#
# Prints `upstream=<sha>` and `head=<sha>` (also appended to $GITHUB_OUTPUT when set).
# FERROSERVO_REMOTE overrides the fork URL (default: SSH, so a deploy key with write access
# must be loaded). Every pushed head gets a `ferrosurf-<date>-<upstream12>` tag, so revs pinned
# by older FerroSurf commits stay reachable after the branch is force-pushed.
# On a conflict it aborts the rebase, lists the conflicting files and exits 1: rebase by hand
# (see docs/servo.md).
set -euo pipefail

fork=${FERROSERVO_REMOTE:-git@github.com:FerroApps/FerroServo.git}
upstream=https://github.com/servo/servo
branch=ferrosurf

emit() {
  echo "$1"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "$1" >> "$GITHUB_OUTPUT"; fi
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git init -q "$work"
cd "$work"
git config user.name "${GIT_AUTHOR_NAME:-github-actions[bot]}"
git config user.email "${GIT_AUTHOR_EMAIL:-41898282+github-actions[bot]@users.noreply.github.com}"
git remote add fork "$fork"
git remote add upstream "$upstream"
# Blobless: the whole commit graph (needed for merge-base/rebase), file contents on demand.
git fetch -q --filter=blob:none fork "+refs/heads/$branch:refs/remotes/fork/$branch"
git fetch -q --filter=blob:none upstream "+refs/heads/main:refs/remotes/upstream/main"

target=${1:-}
if [ -z "$target" ]; then
  target=$(git rev-parse upstream/main)
fi
if ! [[ "$target" =~ ^[0-9a-f]{40}$ ]] || ! git cat-file -e "$target^{commit}" 2>/dev/null; then
  echo "error: '$target' is not a commit of servo/servo main" >&2
  exit 1
fi

old_head=$(git rev-parse "fork/$branch")
base=$(git merge-base "$old_head" "$target")
emit "upstream=$target"
if [ "$base" = "$target" ]; then
  echo "$branch already contains servo/servo@$target"
  emit "head=$old_head"
  exit 0
fi

echo "Rebasing $(git rev-list --count "$base..$old_head") FerroServo commits onto servo/servo@$target"
git checkout -q -B "$branch" "$old_head"
if ! git rebase -q --onto "$target" "$base"; then
  echo "error: conflicts while rebasing FerroServo onto servo/servo@$target:" >&2
  git diff --name-only --diff-filter=U >&2 || true
  git rebase --abort || true
  exit 1
fi

head=$(git rev-parse HEAD)
tag="ferrosurf-$(date -u +%Y%m%d)-${target:0:12}"
git tag -f "$tag" "$head"
git push -q fork "refs/tags/$tag"
git push -q --force-with-lease="$branch:$old_head" fork "$branch"
emit "head=$head"
