#!/usr/bin/env bash
# Checks a release before it is built. The release workflow runs it on a v* tag.
#
# - manifest.toml's version is the tag without its v.
# - Its id is one Prestissimo takes, and so is its DLL's name.
# - It has a name, an author and a description, and says api = 1.
# - It keeps none of the template's placeholders: the id example, the author your-github-name, the
#   description "Say in one line what your plugin does". The plugin list refuses them too.
# - Its repository is this repository's address: Prestissimo installs the manifest as it is, and
#   the plugin list takes only a manifest that names the repository it came from.
# - Cargo.lock is committed, and has the package at the version Cargo.toml gives it, so the
#   release builds what was tested and its build with --locked does not stop. This is checked
#   when Cargo.toml's [package] gives its name and version as values in quotes; otherwise the
#   build finds a stale Cargo.lock itself.
# - The repository was made with "Use this template" on latticelabs-au/prestissimo-plugin, and
#   has the topic prestissimo-plugin: the plugin list takes only such repositories.
#
# Values are read from one line each, in double or single quotes, before any [table].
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

# The first `key = "value"` (or 'value') line's value in the text given, the manifest's top lines
# when none is, or nothing.
value() {
    printf '%s\n' "${2-$text}" | sed -n "/^[[:space:]]*$1[[:space:]]*=/{s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*\"\([^\"]*\)\".*/\1/p;s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*'\([^']*\)'.*/\1/p;q;}"
}

# The first `key = <number>` line's number, or nothing.
number() {
    printf '%s\n' "$text" | sed -n "/^[[:space:]]*$1[[:space:]]*=/{s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*\([0-9][0-9]*\)[[:space:]]*\(#.*\)\{0,1\}$/\1/p;q;}"
}

id=$(value id)
name=$(value name)
version=$(value version)
author=$(value author)
description=$(value description)
repository=$(value repository)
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
[ "$id" != example ] || fail "manifest.toml still has the template's id, example. Set id to your plugin's own id, and the lib name in Cargo.toml with it."
[ -n "$name" ] || fail "manifest.toml has no name. Set name to what Prestissimo shows for the plugin."
[ -n "$author" ] || fail "manifest.toml has no author. Set author to your name or your GitHub name."
[ "${author,,}" != your-github-name ] || fail "manifest.toml still has the template's author, your-github-name. Set author to your name or your GitHub name."
[ -n "$description" ] || fail "manifest.toml has no description. Set description to one line on what the plugin does."
# In any case, and with or without a last full stop.
plain_description=$(printf '%s' "${description,,}" | sed 's/^[[:space:]]*//;s/[[:space:].]*$//')
[ "$plain_description" != "say in one line what your plugin does" ] || fail "manifest.toml still has the template's description. Set description to one line on what your plugin does."
own="https://github.com/$repo"
named=${repository%/}
if [ "${named,,}" != "${own,,}" ]; then
    fail "manifest.toml says repository = \"$repository\", but this repository is $own. Set repository = \"$own\": Prestissimo updates the plugin from there, and the plugin list takes only a manifest that names its own repository."
fi
[ "$api" = 1 ] || fail "manifest.toml says api = ${api:-nothing}, but Prestissimo speaks plugin API 1. Set api = 1, and build against the SDK's plugin-api-v1 tag."

dll=${dll:-$id.dll}
if ! [[ $dll =~ ^[A-Za-z0-9._-]+\.[dD][lL][lL]$ ]]; then
    fail "manifest.toml names the DLL \"$dll\", but it must be a plain file name of letters, digits, ., - and _ that ends in .dll."
fi

# Says how to run the release again once Cargo.lock is fixed.
again="Run cargo build, commit Cargo.lock, and move the tag to that commit: git tag -f $tag, then git push -f origin $tag."

lock="$(dirname "$manifest")/Cargo.lock"
[ -f "$lock" ] || fail "Cargo.lock is not in the repository, but the release builds with --locked, so that it builds what you tested. $again"

# Cargo.lock records the package's own name and version, so a version set in Cargo.toml after the
# last build leaves Cargo.lock behind, and the build with --locked stops. Cargo.toml's [package]
# is read as the manifest is; a version from a workspace is left to the build.
cargo_toml="$(dirname "$manifest")/Cargo.toml"
if [ -f "$cargo_toml" ]; then
    package=$(tr -d '\r' < "$cargo_toml" | sed -n '/^[[:space:]]*\[package\][[:space:]]*\(#.*\)\{0,1\}$/,/^[[:space:]]*\[/p')
    crate=$(value name "$package")
    crate_version=$(value version "$package")
    if [ -n "$crate" ] && [ -n "$crate_version" ]; then
        # Each version Cargo.lock has for a package of that name, one a line.
        locked=$(tr -d '\r' < "$lock" | awk -v name="\"$crate\"" '
            $1 == "[[package]]" { named = 0 }
            $1 == "name" && $2 == "=" { named = ($3 == name) }
            $1 == "version" && $2 == "=" && named { gsub(/"/, "", $3); print $3 }
        ')
        case $'\n'"$locked"$'\n' in
            *$'\n'"$crate_version"$'\n'*) ;;
            *)
                if [ -n "$locked" ]; then
                    fail "Cargo.lock has $crate at version ${locked//$'\n'/ and }, but Cargo.toml says version $crate_version, so the build with --locked would stop. $again"
                fi
                fail "Cargo.lock has no $crate, the package Cargo.toml names, so the build with --locked would stop. $again"
                ;;
        esac
    fi
fi

# One call: the template it was made from on the first line, then its topics, one a line.
about=$("$gh" api "repos/$repo" --jq '(.template_repository.full_name // ""), .topics[]') || fail "The repository could not be read from GitHub. Run this workflow again."
about=${about//$'\r'/}
made_from=${about%%$'\n'*}
[ "$made_from" = latticelabs-au/prestissimo-plugin ] || fail "This repository was not made with \"Use this template\" on latticelabs-au/prestissimo-plugin, so the plugin list will not take it (a fork or a copy is not enough). Make a repository that way, move your code into it, and release from there. Until then, people can install it with prestissimo plugin install $repo."
case $'\n'"$about"$'\n' in
    *$'\n'prestissimo-plugin$'\n'*) ;;
    *) fail "Add the topic prestissimo-plugin to this repository, so the plugin list finds it. Then run this workflow again." ;;
esac

{
    echo "id=$id"
    echo "dll=$dll"
} >> "$output"
echo "$name $version is ready to build: id $id, $dll."
