#!/usr/bin/env bash
# Checks a release before anything is built, so a wrong tag fails in seconds and not after a
# build. The tag must be v plus the workspace version in Cargo.toml, and the release notes for
# that version must be in docs/releases/v<version>.md.
#
#   GITHUB_REF_NAME=v0.3.0 bash .github/scripts/check-release.sh [repository folder]
#
# Under GitHub Actions it also writes `version` and `prerelease` to the step's outputs.
set -euo pipefail

root="${1:-.}"
tag="${GITHUB_REF_NAME:-}"

fail() {
  echo "::error::$1"
  exit 1
}

[ -f "$root/Cargo.toml" ] || fail "There is no Cargo.toml in $root."
[ -n "$tag" ] || fail "GITHUB_REF_NAME is empty: this runs for a pushed tag."

# The `version` line of [workspace.package]. Plugins and the template keep versions of their own,
# so no other section counts.
version=$(tr -d '\r' < "$root/Cargo.toml" | awk '
  /^\[/ { in_section = ($0 == "[workspace.package]"); next }
  in_section && /^version[ \t]*=/ { sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; exit }
')
[ -n "$version" ] || fail "Cargo.toml has no version under [workspace.package]."
if ! printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
  fail "The workspace version \"$version\" is not a version like 1.2.3 or 1.2.3-rc.1."
fi

if [ "$tag" != "v$version" ]; then
  fail "The tag $tag does not match the workspace version $version in Cargo.toml: the tag for this commit is v$version. Fix the version or the tag, and push the tag again."
fi

notes="$root/docs/releases/v$version.md"
if [ ! -f "$notes" ] || ! grep -q '[^[:space:]]' "$notes"; then
  fail "The release notes docs/releases/v$version.md are missing or empty. Write what changed for the user, commit the file, and move the tag to that commit."
fi

prerelease=false
case "$version" in *-*) prerelease=true ;; esac

echo "Tag $tag matches workspace version $version; notes are in docs/releases/v$version.md (prerelease: $prerelease)."
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  {
    echo "version=$version"
    echo "prerelease=$prerelease"
  } >> "$GITHUB_OUTPUT"
fi
