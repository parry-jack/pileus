#!/usr/bin/env bash
# Deploys an artifact of this run to GitHub Pages and waits for the result: ci/publish-site.sh ARTIFACT_ID
# https://docs.github.com/en/rest/pages/pages#create-a-github-pages-deployment
set -euo pipefail
pages="repos/$GITHUB_REPOSITORY/pages"
address=$(gh api "$pages" --jq .html_url)

# Pass the OIDC token through standard input, so that it doesn't appear in the process list.
answer=$(
  curl --silent --show-error --fail --config - <<< "url = \"$ACTIONS_ID_TOKEN_REQUEST_URL\"
header = \"Authorization: Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN\"" |
    jq '{artifact_id: ($artifact | tonumber), pages_build_version: $version, oidc_token: .value}' \
      --arg artifact "$1" --arg version "$GITHUB_SHA" |
    gh api --method POST "$pages/deployments" --input -
)
id=$(jq --raw-output .id <<< "$answer")

for _ in {1..60}; do
  status=$(gh api "$pages/deployments/$id" --jq .status)
  echo "$status"
  case $status in
  succeed)
    echo "address=$address" >> "$GITHUB_OUTPUT"
    exit 0
    ;;
  deployment_cancelled | deployment_failed | deployment_content_failed | deployment_attempt_error | deployment_lost) exit 1 ;;
  esac
  sleep 10
done
echo "The deployment didn't finish within ten minutes" >&2
exit 1
