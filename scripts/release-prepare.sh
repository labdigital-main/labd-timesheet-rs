#!/usr/bin/env bash
# The Release workflow's first step (see "Releasing" in the README): decides the
# version and the commit to release, and writes `version` and `sha` to
# $GITHUB_OUTPUT.
# - Pending changesets: apply them (`npm run version`) in a release PR, merge it
#   through main's merge queue once a person has approved it, and release the
#   merge commit.
# - None: release main as it is, unless its version is already released.
set -euo pipefail

: "${GH_TOKEN:?}" "${GITHUB_OUTPUT:?}"
branch=release/next # one branch, so a re-run updates the open release PR
wait_minutes=60     # for the approval

pending=$(find .changeset -maxdepth 1 -name '*.md' ! -name README.md | wc -l)
if [ "$pending" -gt 0 ]; then
  npm run version
fi
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
# (the checkout has every tag)
if git rev-parse -q --verify "refs/tags/v$version" >/dev/null; then
  echo "::error::v$version is already released, and no pending changeset changes the version. Describe changes with \`npx changeset\` in their pull requests first."
  exit 1
fi

if [ "$pending" -eq 0 ]; then
  echo "No pending changesets: releasing v$version as it is on main."
  sha=$(git rev-parse HEAD)
else
  title="chore: release v$version"
  git config user.name "github-actions[bot]"
  git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
  git add -A
  git commit -q -m "$title"
  gh auth setup-git
  # a re-run with nothing new keeps the PR's commit: a new one would take the PR
  # out of the merge queue, and may need a new approval
  if git fetch -q origin "refs/heads/$branch" 2>/dev/null && git diff --quiet HEAD FETCH_HEAD; then
    echo "$branch already has this release."
  else
    git push --force -q origin "HEAD:refs/heads/$branch"
  fi
  url=$(gh pr list --head "$branch" --state open --json url -q '.[0].url')
  if [ -n "$url" ]; then
    gh pr edit "$url" --title "$title" >/dev/null
  else
    url=$(gh pr create --base main --head "$branch" --title "$title" \
      --body "Version bump and CHANGELOG for v$version, from the pending changesets. Approve it: the Release workflow then merges it, and builds and publishes the release.")
  fi
  echo "::notice::Release PR, to approve: $url"

  deadline=$(($(date +%s) + wait_minutes * 60))
  while :; do
    # (a failed call is retried, until the deadline)
    pr=$(gh pr view "$url" --json state,mergeCommit -q '.state + " " + (.mergeCommit.oid // "")') || pr="UNKNOWN "
    state=${pr%% *} sha=${pr#* }
    case $state in
      MERGED) break ;;
      CLOSED) echo "::error::The release PR was closed without merging: $url"; exit 1 ;;
    esac
    if [ "$(date +%s)" -ge "$deadline" ]; then
      echo "::error::The release PR wasn't merged within $wait_minutes minutes: $url. Approve and merge it, then run the Release workflow again: it then releases v$version."
      exit 1
    fi
    # into main's merge queue; this only succeeds once the PR is approved
    merge=$(gh pr merge "$url" 2>&1) || true
    echo "waiting for $url to be approved and merged ($state; gh pr merge: ${merge##*$'\n'})"
    sleep 30
  done
  [ -n "$sha" ] || { echo "::error::GitHub gives no merge commit for $url. Run the Release workflow again."; exit 1; }
  echo "Merged as $sha."

  # the queue merges onto main as it is then: pull requests merged while this
  # one waited are in the release, but their changesets are left for the next
  git fetch -q origin main
  late=$(git ls-tree --name-only "$sha" .changeset/ | grep '\.md$' | grep -v '/README\.md$' || true)
  if [ -n "$late" ]; then
    echo "::warning::v$version includes changes merged while the release PR waited, but not their changelog entries; these changesets go into the next release: $(echo "$late" | tr '\n' ' ')"
  fi
fi

echo "version=$version" >>"$GITHUB_OUTPUT"
echo "sha=$sha" >>"$GITHUB_OUTPUT"
