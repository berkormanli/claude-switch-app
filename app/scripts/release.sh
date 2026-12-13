#!/usr/bin/env bash
# Set the app version, commit it and create the matching tag. Pushing the tag publishes a
# GitHub Release with the macOS and Windows installers (.github/workflows/release.yml).
#
#   app/scripts/release.sh 0.2.0
#   git push origin main v0.2.0
set -euo pipefail

version="${1:-}"
if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "usage: $0 X.Y.Z" >&2
  exit 1
fi
cd "$(dirname "$0")/.."

if [ -n "$(git status --porcelain)" ]; then
  echo "Commit or stash your changes first." >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/v$version" >/dev/null; then
  echo "Tag v$version already exists." >&2
  exit 1
fi

# Replace only the top-level version string, keeping each file's formatting.
for f in src-tauri/tauri.conf.json package.json; do
  python3 - "$f" "$version" <<'PY'
import json, re, sys
path, version = sys.argv[1], sys.argv[2]
text = open(path).read()
text = re.sub(r'^(  "version":\s*")[^"]*(")', lambda m: m.group(1) + version + m.group(2), text, count=1, flags=re.M)
assert json.loads(text)["version"] == version, f"could not set the version in {path}"
open(path, "w").write(text)
PY
done
# Only the [package] version (the first `version =` line).
python3 - src-tauri/Cargo.toml "$version" <<'PY'
import re, sys
path, version = sys.argv[1], sys.argv[2]
text = open(path).read()
text = re.sub(r'(?m)^version = "[^"]*"', f'version = "{version}"', text, count=1)
open(path, "w").write(text)
PY
# Refresh Cargo.lock for the new package version.
(cd src-tauri && cargo metadata --format-version 1 >/dev/null)
if [ -f package-lock.json ]; then npm install --package-lock-only --ignore-scripts >/dev/null; fi

git add src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock package.json
[ -f package-lock.json ] && git add package-lock.json
git commit -m "chore(release): v$version"
git tag -a "v$version" -m "Claude Switch v$version"
echo
echo "Tagged v$version. Publish it with:"
echo "  git push origin HEAD v$version"
