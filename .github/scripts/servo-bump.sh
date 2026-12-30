#!/usr/bin/env bash
# Moves the pinned Servo revision (crates/ferrosurf/Cargo.toml) to a newer commit of our fork
# FerroApps/FerroServo and refreshes Cargo.lock for the Servo packages only. The fork's
# `ferrosurf` branch is upstream servo/servo plus our patches; ferroservo-rebase.sh moves it onto
# a newer upstream commit first.
#
#   .github/scripts/servo-bump.sh            # head of FerroServo `ferrosurf`
#   .github/scripts/servo-bump.sh <sha>      # a specific full commit SHA of the fork
#
# Prints the old and new revisions as `old=<sha>` / `new=<sha>` lines (also appended to
# $GITHUB_OUTPUT when set). Exits 0 without touching anything when already up to date.
set -euo pipefail

manifest=crates/ferrosurf/Cargo.toml
repo=https://github.com/FerroApps/FerroServo
branch=ferrosurf

old=$(sed -nE "s|^servo = \\{ git = \"$repo\", rev = \"([0-9a-f]{40})\".*|\\1|p" "$manifest" | sort -u)
if [ -z "$old" ]; then
  echo "error: no pinned servo rev found in $manifest" >&2
  exit 1
fi
# The Linux-only `servo` entry (media-gstreamer) must stay on the same rev as the main one.
if [ "$(printf '%s\n' "$old" | wc -l)" -ne 1 ]; then
  echo "error: the servo entries in $manifest pin different revs:" $old >&2
  exit 1
fi

new=${1:-}
if [ -z "$new" ]; then
  new=$(git ls-remote "$repo" "refs/heads/$branch" | cut -f1)
fi
if ! [[ "$new" =~ ^[0-9a-f]{40}$ ]]; then
  echo "error: '$new' is not a full commit SHA" >&2
  exit 1
fi

emit() {
  echo "$1"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "$1" >> "$GITHUB_OUTPUT"; fi
}
emit "old=$old"
emit "new=$new"

if [ "$old" = "$new" ]; then
  echo "Servo is already pinned to $new"
  exit 0
fi

sed -i -E "s|(^servo = \\{ git = \"$repo\", rev = \")$old\"|\\1$new\"|" "$manifest"
# Re-resolves the servo git source (and whatever its new manifests require, e.g. a newer stylo
# rev); everything else in Cargo.lock stays as it is.
cargo update -p servo
