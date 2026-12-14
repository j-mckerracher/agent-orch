#!/usr/bin/env bash
# Builds a commit of the GitHub repository, not the local checkout, and opens it as a smoke instance through
# local-instance.mjs. The source is downloaded into a temporary folder that is deleted on exit.
#
#   scripts/smoke/github-instance.sh [ref] [local-instance.mjs options]
#
# ref defaults to the repository's default branch. MCAO_REPO overrides the repository, and CARGO_TARGET_DIR
# overrides the shared build cache.
set -euo pipefail

repo=${MCAO_REPO:-mc-innersource/motif-mcao}
# A first argument that starts with - is a launcher option, not a ref.
ref=
if [[ $# -gt 0 && $1 != -* ]]; then
  ref=$1
  shift
fi
ref=${ref:-$(gh api "repos/$repo" --jq .default_branch)}
sha=$(gh api "repos/$repo/commits/$ref" --jq .sha)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/cargo-target/motif-mcao}"

# Node resolves /var to /private/var when it loads the launcher, but not in argv.
tmp_dir=$(cd -- "${TMPDIR:-/tmp}" && pwd -P)
src=$(mktemp -d "${tmp_dir%/}/mcao-smoke.XXXXXXXX")
trap '/bin/rm -rf -- "$src"' EXIT

printf 'Building %s at %s\n' "$ref" "$sha"
gh api "repos/$repo/tarball/$sha" | tar -xzf - -C "$src" --strip-components=1
node "$src/scripts/smoke/local-instance.mjs" "$@"
