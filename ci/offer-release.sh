#!/usr/bin/env bash
# Creates or updates the release pull request from the changes made by ci/next_release.py. Needs GH_TOKEN.
set -euo pipefail
cd "$(dirname "$0")/.."
branch=release/next
if git diff --quiet; then
  echo "Nothing to release"
  exit 0
fi
version=$(PYTHONPATH=ci python3 -c 'import version; print(version.current())')
title="chore: release $version"
git config user.name 'github-actions[bot]'
git config user.email '41898282+github-actions[bot]@users.noreply.github.com'
git switch --quiet --force-create "$branch"
git commit --quiet --message "$title" -- Cargo.toml Cargo.lock CHANGELOG.md
gh auth setup-git
git push --quiet --force origin "$branch"

body="To release $version, merge this and push a signed tag. See RELEASING.md.

$(python3 ci/changelog.py "$version")"
if number=$(gh pr list --head "$branch" --state open --json number --jq '.[0].number') && [ -n "$number" ]; then
  gh pr edit "$number" --title "$title" --body "$body"
else
  gh pr create --head "$branch" --base main --title "$title" --body "$body"
fi
