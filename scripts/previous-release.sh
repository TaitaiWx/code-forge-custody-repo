#!/usr/bin/env bash
# Fetch the previous published Linux amd64 server for release upgrade rehearsals.
set -euo pipefail

if [[ $# != 3 ]]; then
  echo 'Usage: previous-release.sh OWNER/REPO CURRENT_TAG OUTPUT_DIR' >&2
  exit 2
fi
repository="$1"
current="$2"
output="$3"
current_version=''
if [[ "$current" =~ ^v([0-9]+\.[0-9]+\.[0-9]+)([-+][0-9A-Za-z.+_-]+)?$ ]]; then
  current_version="${BASH_REMATCH[1]}"
fi

published="$(gh api --paginate "repos/$repository/releases?per_page=100" --jq '
  .[] | select(.draft == false and .prerelease == false) | .tag_name
  | select(test("^v[0-9]+\\.[0-9]+\\.[0-9]+$"))
')"
tag="$(git tag --merged HEAD --sort=-version:refname | awk -v published="$published" -v current="$current_version" -v tag="$current" '
  BEGIN {
    split(current, target, "[.]")
    split(published, releases, "\n")
    for (i in releases) available[releases[i]] = 1
  }
  $0 in available && !found && $0 != tag {
    if (current == "") { print; found = 1; next }
    split(substr($0, 2), version, "[.]")
    for (i = 1; i <= 3; i++) {
      if (version[i] + 0 < target[i] + 0) { print; found = 1; break }
      if (version[i] + 0 > target[i] + 0) break
    }
  }
')"
if [[ -z "$tag" ]]; then
  echo 'No earlier published stable release is reachable from this tag' >&2
  exit 0
fi

mkdir -p -- "$output"
gh release download "$tag" --repo "$repository" --dir "$output" \
  --pattern SHA256SUMS --pattern SHA256SUMS-rust \
  --pattern "forged-$tag-linux-amd64" --pattern "forged-rust-$tag-linux-amd64" >&2
if [[ -f "$output/SHA256SUMS-rust" ]]; then
  runtime=rust
  manifest=SHA256SUMS-rust
  asset="forged-rust-$tag-linux-amd64"
else
  runtime=go
  manifest=SHA256SUMS
  asset="forged-$tag-linux-amd64"
fi
digest="$(awk -v asset="$asset" '{ sub(/^\*/, "", $2); sub(/^\.\//, "", $2) } $2 == asset { print $1 }' "$output/$manifest")"
if [[ ! "$digest" =~ ^[[:xdigit:]]{64}$ || ! -s "$output/$asset" ]]; then
  echo "Missing asset or invalid checksum for $asset in release $tag" >&2
  exit 1
fi
(
  cd "$output"
  printf '%s  %s\n' "$digest" "$asset" | sha256sum -c - >&2
)
install -m 0755 "$output/$asset" "$output/previous-forged"
printf 'tag=%s\nruntime=%s\n' "$tag" "$runtime"
