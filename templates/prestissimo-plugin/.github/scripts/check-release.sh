#!/usr/bin/env bash
# Checks a release before it is built. The release workflow runs it on a v* tag.
#
# - manifest.toml's version is the tag without its v.
# - Its id is one Prestissimo takes, and so is its DLL's name.
# - It says api = 1.
# - Cargo.lock is committed, so the release builds what was tested.
# - The repository has the topic prestissimo-plugin, which is how the plugin list finds it.
#
# Each failure is one sentence that says the fix. Once all pass, it writes id and dll to
# $GITHUB_OUTPUT.
#
# Needs GITHUB_REF_NAME (the tag), GITHUB_REPOSITORY (owner/repo), GITHUB_OUTPUT, and gh signed
# in (GH_TOKEN). GH names another gh to use, for a dry run. The manifest is manifest.toml, or the
# path given.

set -euo pipefail

gh=${GH:-gh}
manifest=${1:-manifest.toml}
tag=${GITHUB_REF_NAME:?is not set: run this from the release workflow, on a tag}
repo=${GITHUB_REPOSITORY:?is not set: run this from the release workflow}
output=${GITHUB_OUTPUT:?is not set: run this from the release workflow}

# Says why the release stops, as an error GitHub shows on the run, and stops.
fail() {
    echo "::error::$*"
    exit 1
}

[ -f "$manifest" ] || fail "There is no $manifest. Put the plugin's manifest at the top of the repository."

# The manifest's top lines, before any [table], without carriage returns.
text=$(tr -d '\r' < "$manifest" | sed -n '/^[[:space:]]*\[/q;p')

# The first `key = "value"` line's value, or nothing.
value() {
    printf '%s\n' "$text" | sed -n "/^[[:space:]]*$1[[:space:]]*=/{s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*\"\([^\"]*\)\".*/\1/p;q;}"
}

# The first `key = <number>` line's number, or nothing.
number() {
    printf '%s\n' "$text" | sed -n "/^[[:space:]]*$1[[:space:]]*=/{s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*\([0-9][0-9]*\)[[:space:]]*\(#.*\)\{0,1\}$/\1/p;q;}"
}

id=$(value id)
name=$(value name)
version=$(value version)
api=$(number api)
dll=$(value dll)

[ -n "$version" ] || fail "manifest.toml has no version. Set version = \"${tag#v}\", to match the tag."
[ "$tag" = "v$version" ] || fail "The tag is $tag, but manifest.toml says version $version. Tag the release v$version, or set version = \"${tag#v}\" in manifest.toml and tag again."

if ! [[ $id =~ ^[a-z0-9][a-z0-9_-]{0,63}$ ]]; then
    fail "manifest.toml has the id \"$id\", but an id is lowercase letters, digits, - and _ only, starting with a letter or digit, at most 64 characters. Change it, and the lib name in Cargo.toml with it."
fi
case $id in
    apple-music | setup | connect | signin | plugin | con | prn | aux | nul | com[0-9] | lpt[0-9])
        fail "manifest.toml has the id \"$id\", which Prestissimo or Windows uses itself. Choose another, and change the lib name in Cargo.toml with it."
        ;;
esac
[ -n "$name" ] || fail "manifest.toml has no name. Set name to what Prestissimo shows for the plugin."
[ "$api" = 1 ] || fail "manifest.toml says api = ${api:-nothing}, but Prestissimo speaks plugin API 1. Set api = 1, and build against the SDK's plugin-api-v1 tag."

dll=${dll:-$id.dll}
if ! [[ $dll =~ ^[A-Za-z0-9._-]+\.[dD][lL][lL]$ ]]; then
    fail "manifest.toml names the DLL \"$dll\", but it must be a plain file name of letters, digits, ., - and _ that ends in .dll."
fi

[ -f "$(dirname "$manifest")/Cargo.lock" ] || fail "Cargo.lock is not in the repository. Run cargo build, commit Cargo.lock, and tag again: the release builds with --locked, so it builds what you tested."

topics=$("$gh" api "repos/$repo" --jq '.topics[]') || fail "The repository's topics could not be read from GitHub. Run this workflow again."
topics=${topics//$'\r'/}
case $'\n'"$topics"$'\n' in
    *$'\n'prestissimo-plugin$'\n'*) ;;
    *) fail "Add the topic prestissimo-plugin to this repository, so the plugin list finds it. Then run this workflow again." ;;
esac

{
    echo "id=$id"
    echo "dll=$dll"
} >> "$output"
echo "$name $version is ready to build: id $id, $dll."
