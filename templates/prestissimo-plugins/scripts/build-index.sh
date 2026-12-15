#!/usr/bin/env bash
# Builds the plugin list, index.json, from GitHub. The index workflow runs it every hour.
#
# It writes the index to stdout, and a line to stderr for each repository left out:
# "left out <owner>/<repo>: <why>". A plugin is listed when:
#
# 1. its repository has the topic prestissimo-plugin;
# 2. it was made from the template latticelabs-au/prestissimo-plugin, and is not archived;
# 3. its latest release has manifest.toml and the DLL among its files;
# 4. the manifest has an id Prestissimo takes, a name, api = 1, and the version the tag names
#    (v<version>);
# 5. the DLL has an attestation that the repository's own workflow built it from that tag, on
#    GitHub's runners (gh attestation verify);
# 6. no repository made earlier claims its id. The first repository whose latest release names an
#    id holds it, even while that release is left out, so an id never moves from one plugin to
#    another between hours.
#
# Entries are sorted by id. Each holds the manifest's id, name, author, description and version,
# the repository, the API version, the release's manifest and DLL addresses and the DLL's
# SHA-256, as Prestissimo reads them.
#
# Needs bash, gh signed in (GH_TOKEN), jq and sha256sum. GH names another gh to use, for the dry
# run (test/dry-run.sh). It stops with an error, and writes nothing, when the search fails.

set -euo pipefail

gh=${GH:-gh}
template=latticelabs-au/prestissimo-plugin

# jq.exe on Windows ends lines with CRLF unless told otherwise.
case ${OSTYPE:-} in
    msys* | cygwin*) jq() { command jq -b "$@"; } ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Says why a repository is left out.
leave() {
    echo "left out $1: $2" >&2
}

# The first `key = "value"` line's value in the manifest text $1, before any [table], or nothing.
value() {
    printf '%s\n' "$1" | sed -n "/^[[:space:]]*\[/q;/^[[:space:]]*$2[[:space:]]*=/{s/^[[:space:]]*$2[[:space:]]*=[[:space:]]*\"\([^\"]*\)\".*/\1/p;q;}"
}

# The first `key = <number>` line's number in the manifest text $1, or nothing.
number() {
    printf '%s\n' "$1" | sed -n "/^[[:space:]]*\[/q;/^[[:space:]]*$2[[:space:]]*=/{s/^[[:space:]]*$2[[:space:]]*=[[:space:]]*\([0-9][0-9]*\)[[:space:]]*\(#.*\)\{0,1\}$/\1/p;q;}"
}

# Whether $1 is an id Prestissimo takes (crates/pluginhost/src/manifest.rs, check_id).
sound_id() {
    [[ $1 =~ ^[a-z0-9][a-z0-9_-]{0,63}$ ]] || return 1
    case $1 in
        apple-music | setup | connect | signin | plugin | con | prn | aux | nul | com[0-9] | lpt[0-9]) return 1 ;;
    esac
}

# Every repository with the topic, once each, the earliest made first.
"$gh" api -X GET search/repositories -f q=topic:prestissimo-plugin -f per_page=100 --paginate > "$work/search.json"
jq -c -s '[.[].items[]] | unique_by(.full_name) | sort_by(.created_at, .full_name) | .[] | {repo: .full_name, owner: .owner.login, archived: .archived}' "$work/search.json" > "$work/repos.jsonl"

# Ids held, one "<id> <repo>" a line.
: > "$work/held.txt"
: > "$work/entries.jsonl"

while IFS= read -r line <&3; do
    repo=$(jq -r .repo <<< "$line")
    owner=$(jq -r .owner <<< "$line")
    if [ "$(jq -r .archived <<< "$line")" = true ]; then
        leave "$repo" "it is archived"
        continue
    fi

    made_from=$("$gh" api "repos/$repo" 2> /dev/null | jq -r '.template_repository.full_name // ""') || {
        leave "$repo" "it could not be read from GitHub"
        continue
    }
    if [ "$made_from" != "$template" ]; then
        leave "$repo" "it was not made from the template $template"
        continue
    fi

    release=$("$gh" api "repos/$repo/releases/latest" 2> /dev/null) || {
        leave "$repo" "it has no release"
        continue
    }
    tag=$(jq -r '.tag_name' <<< "$release")
    manifest_url=$(jq -r '[.assets[] | select(.name == "manifest.toml")][0].browser_download_url // ""' <<< "$release")
    if [ -z "$manifest_url" ]; then
        leave "$repo" "its latest release, $tag, has no manifest.toml"
        continue
    fi

    dir="$work/$(printf '%s' "$repo" | tr '/' '_')"
    mkdir -p "$dir"
    "$gh" release download "$tag" --repo "$repo" --pattern manifest.toml --output "$dir/manifest.toml" 2> /dev/null || {
        leave "$repo" "its manifest.toml could not be downloaded"
        continue
    }
    text=$(tr -d '\r' < "$dir/manifest.toml")
    id=$(value "$text" id)
    name=$(value "$text" name)
    version=$(value "$text" version)
    author=$(value "$text" author)
    description=$(value "$text" description)
    api=$(number "$text" api)
    dll=$(value "$text" dll)

    if ! sound_id "$id"; then
        leave "$repo" "its manifest's id \"$id\" is not one Prestissimo takes"
        continue
    fi
    holder=$(awk -v id="$id" '$1 == id { print $2; exit }' "$work/held.txt")
    if [ -n "$holder" ]; then
        leave "$repo" "the id $id belongs to $holder, made earlier"
        continue
    fi
    echo "$id $repo" >> "$work/held.txt"

    if [ -z "$name" ] || [ -z "$version" ]; then
        leave "$repo" "its manifest has no name or no version"
        continue
    fi
    if [ "$api" != 1 ]; then
        leave "$repo" "it is made for plugin API ${api:-nothing}, and the list is for API 1"
        continue
    fi
    if [ "$tag" != "v$version" ]; then
        leave "$repo" "its tag is $tag, but its manifest says version $version"
        continue
    fi
    dll=${dll:-$id.dll}
    if ! [[ $dll =~ ^[A-Za-z0-9._-]+\.[dD][lL][lL]$ ]]; then
        leave "$repo" "its manifest names the DLL \"$dll\", which is not a plain file name"
        continue
    fi
    dll_url=$(jq -r --arg dll "$dll" '[.assets[] | select(.name == $dll)][0].browser_download_url // ""' <<< "$release")
    if [ -z "$dll_url" ]; then
        leave "$repo" "its latest release, $tag, has no $dll"
        continue
    fi

    "$gh" release download "$tag" --repo "$repo" --pattern "$dll" --output "$dir/$dll" 2> /dev/null || {
        leave "$repo" "$dll could not be downloaded"
        continue
    }
    "$gh" attestation verify "$dir/$dll" --repo "$repo" --source-ref "refs/tags/$tag" --deny-self-hosted-runners > /dev/null 2>&1 || {
        leave "$repo" "$dll has no attestation that this repository's own workflow built it from $tag on GitHub's runners"
        continue
    }
    sum=$(sha256sum < "$dir/$dll")
    sum=${sum%% *}

    jq -n -c \
        --arg id "$id" --arg name "$name" --arg author "${author:-$owner}" --arg description "$description" \
        --arg repository "https://github.com/$repo" --arg version "$version" \
        --arg manifest "$manifest_url" --arg dll "$dll_url" --arg sha256 "$sum" \
        '{id: $id, name: $name, author: $author, description: $description, repository: $repository, version: $version, api: 1, manifest: $manifest, dll: $dll, sha256: $sha256}' \
        >> "$work/entries.jsonl"
done 3< "$work/repos.jsonl"

jq -s --arg generated "$(date -u +%Y-%m-%dT%H:%M:%SZ)" '{version: 1, generated: $generated, plugins: sort_by(.id)}' "$work/entries.jsonl"
