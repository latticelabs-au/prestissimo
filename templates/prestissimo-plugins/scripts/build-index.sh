#!/usr/bin/env bash
# Builds the plugin list, index.json, from GitHub. The index workflow runs it every hour.
#
# It writes the index to stdout, and a line to stderr for each repository left out ("left out
# <owner>/<repo>: <why>") or kept as the last list had it ("kept <owner>/<repo> as the last list
# had it: <why>"). A plugin is listed when:
#
# 1. its repository has the topic prestissimo-plugin;
# 2. it was made from the template latticelabs-au/prestissimo-plugin, and is not archived;
# 3. its latest release has manifest.toml and the DLL among its files;
# 4. the manifest has an id Prestissimo takes, a name, a version, an author, a description,
#    api = 1, the repository's own address as its repository, and the version the tag names
#    (v<version>), and none of the template's placeholders (the id example, the author
#    your-github-name, the description "Say in one line what your plugin does");
# 5. the DLL has an attestation that the repository's own workflow built it from that tag, on
#    GitHub's runners (gh attestation verify);
# 6. no other repository holds its id.
#
# Ids are held in held-ids.json (HELD). A repository holds an id once a release of it is listed,
# and keeps it for good: archived, deleted, renamed or left out later, it still holds it. So an
# id never moves from one plugin to another, and a repository that never had a plugin listed
# holds nothing. When two repositories that pass every check name an id nobody holds, the one
# made earlier gets it. The script rewrites HELD as it finishes.
#
# GitHub's answers: a definite one (not found, no attestation, a check that fails) leaves a
# repository out. A call that fails (a rate limit, a server error, the network) keeps the
# repository's entries as the last list (INDEX) had them, so no plugin drops out of the list, and
# no id comes free, because GitHub stumbled. When the search itself fails or is incomplete, the
# script stops with an error and writes nothing.
#
# Entries are sorted by id. Each holds the manifest's id, name, author, description and version,
# the repository and GitHub's id for it (repo_id), the API version, the release's manifest and
# DLL addresses and the DLL's SHA-256, as Prestissimo reads them. A repository keeps its GitHub id
# when it is renamed, so Prestissimo matches a renamed plugin's updates by it.
#
# Needs bash, gh signed in (GH_TOKEN), jq and sha256sum. INDEX (index.json) and HELD
# (held-ids.json) name the last list and the ids held; either may be missing. GH names another gh
# to use, for the dry run (test/dry-run.sh).

set -euo pipefail

gh=${GH:-gh}
index=${INDEX:-index.json}
held_ids=${HELD:-held-ids.json}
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

# Runs gh with these arguments, its answer on stdout. On failure, what it said is in
# $work/err, and it gives 1 for a definite answer (not found, gone) or 2 for a call that failed.
call() {
    if "$gh" "$@" 2> "$work/err"; then
        return 0
    fi
    if grep -qE 'HTTP (404|410|451)' "$work/err"; then
        return 1
    fi
    return 2
}

# What the last call said, on one line.
said() {
    tr -s '\r\n\t' '   ' < "$work/err" | cut -c1-200 | sed 's/[[:space:]]*$//'
}

# Keeps the entries the last list had for repository $1 (GitHub's id $2), whose call failed, or
# leaves it out for now when the last list had none. $3 says what failed. A kept entry gets
# repo_id, should the last list be from before entries had it.
keep() {
    local kept=0 id repo_id _rest
    while read -r id repo_id _rest; do
        [ "$repo_id" = "$2" ] || continue
        if jq -e -c --arg id "$id" --argjson repo_id "$2" 'select(.id == $id) | .repo_id = $repo_id' "$work/previous.jsonl" >> "$work/entries.jsonl"; then
            kept=1
        fi
    done < "$work/held.txt"
    if [ "$kept" = 1 ]; then
        echo "kept $1 as the last list had it: $3" >&2
    else
        leave "$1" "$3"
    fi
}

# The first `key = "value"` (or 'value') line's value in the manifest text $1, before any
# [table], or nothing.
value() {
    printf '%s\n' "$1" | sed -n "/^[[:space:]]*\[/q;/^[[:space:]]*$2[[:space:]]*=/{s/^[[:space:]]*$2[[:space:]]*=[[:space:]]*\"\([^\"]*\)\".*/\1/p;s/^[[:space:]]*$2[[:space:]]*=[[:space:]]*'\([^']*\)'.*/\1/p;q;}"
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

# The last list's entries, and the ids held, one "<id> <GitHub's repository id> <owner/repo>" a
# line.
if [ -f "$index" ]; then
    jq -c '.plugins[]?' "$index" > "$work/previous.jsonl"
else
    : > "$work/previous.jsonl"
fi
if [ -f "$held_ids" ]; then
    jq -r '.[] | "\(.id) \(.repo_id) \(.repository)"' "$held_ids" > "$work/held.txt"
else
    : > "$work/held.txt"
fi
: > "$work/entries.jsonl"

# Every repository with the topic, once each, the earliest made first. A search that fails or
# comes back incomplete stops the run: a list built from part of GitHub would drop plugins.
if ! "$gh" api -X GET search/repositories -f q=topic:prestissimo-plugin -f per_page=100 --paginate > "$work/search.json" 2> "$work/err"; then
    echo "The search for repositories failed, so no list was made: $(said)" >&2
    exit 1
fi
if jq -e -s 'any(.[]; .incomplete_results == true)' "$work/search.json" > /dev/null; then
    echo "GitHub's search came back incomplete, so no list was made." >&2
    exit 1
fi
jq -c -s '[.[].items[]] | unique_by(.id) | sort_by(.created_at, .full_name) | .[] | {repo: .full_name, id: .id, archived: .archived}' "$work/search.json" > "$work/repos.jsonl"

while IFS= read -r line <&3; do
    repo=$(jq -r .repo <<< "$line")
    repo_id=$(jq -r .id <<< "$line")
    if [ "$(jq -r .archived <<< "$line")" = true ]; then
        leave "$repo" "it is archived"
        continue
    fi

    status=0
    info=$(call api "repos/$repo") || status=$?
    case $status in
        1) leave "$repo" "it was not found on GitHub"; continue ;;
        2) keep "$repo" "$repo_id" "it could not be read from GitHub now ($(said))"; continue ;;
    esac
    made_from=$(jq -r '.template_repository.full_name // ""' <<< "$info")
    if [ "$made_from" != "$template" ]; then
        leave "$repo" "it was not made from the template $template"
        continue
    fi

    status=0
    release=$(call api "repos/$repo/releases/latest") || status=$?
    case $status in
        1) leave "$repo" "it has no release"; continue ;;
        2) keep "$repo" "$repo_id" "its latest release could not be read now ($(said))"; continue ;;
    esac
    tag=$(jq -r '.tag_name' <<< "$release")
    manifest_url=$(jq -r '[.assets[] | select(.name == "manifest.toml")][0].browser_download_url // ""' <<< "$release")
    if [ -z "$manifest_url" ]; then
        leave "$repo" "its latest release, $tag, has no manifest.toml"
        continue
    fi

    dir="$work/$(printf '%s' "$repo" | tr '/' '_')"
    mkdir -p "$dir"
    # The release lists the file, so a download that fails is GitHub stumbling.
    call release download "$tag" --repo "$repo" --pattern manifest.toml --output "$dir/manifest.toml" > /dev/null || {
        keep "$repo" "$repo_id" "its manifest.toml could not be downloaded now ($(said))"
        continue
    }
    text=$(tr -d '\r' < "$dir/manifest.toml")
    id=$(value "$text" id)
    name=$(value "$text" name)
    version=$(value "$text" version)
    author=$(value "$text" author)
    description=$(value "$text" description)
    repository=$(value "$text" repository)
    api=$(number "$text" api)
    dll=$(value "$text" dll)

    if ! sound_id "$id"; then
        leave "$repo" "its manifest's id \"$id\" is not one Prestissimo takes"
        continue
    fi
    if [ "$id" = example ]; then
        leave "$repo" "its manifest keeps the template's id, example: set id to the plugin's own id, and the lib name in Cargo.toml with it"
        continue
    fi
    holder=$(awk -v id="$id" '$1 == id { print $2 " " $3; exit }' "$work/held.txt")
    if [ -n "$holder" ] && [ "${holder%% *}" != "$repo_id" ]; then
        leave "$repo" "the id $id belongs to ${holder#* }, which was listed first"
        continue
    fi
    missing=
    for field in name version author description repository; do
        [ -n "${!field}" ] || missing="${missing:+$missing, }$field"
    done
    if [ -n "$missing" ]; then
        leave "$repo" "its manifest has no $missing (each a value on one line, in quotes)"
        continue
    fi
    # The template's placeholders, in any case and with or without a last full stop.
    if [ "${author,,}" = your-github-name ]; then
        leave "$repo" "its manifest keeps the template's author, your-github-name: set author to the author's name or GitHub name"
        continue
    fi
    if [ "$(printf '%s' "${description,,}" | sed 's/^[[:space:]]*//;s/[[:space:].]*$//')" = "say in one line what your plugin does" ]; then
        leave "$repo" "its manifest keeps the template's description: set description to one line on what the plugin does"
        continue
    fi
    # GitHub's names are in any case.
    own="https://github.com/$repo"
    named=${repository%/}
    if [ "${named,,}" != "${own,,}" ]; then
        leave "$repo" "its manifest names the repository $repository, not https://github.com/$repo"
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

    call release download "$tag" --repo "$repo" --pattern "$dll" --output "$dir/$dll" > /dev/null || {
        keep "$repo" "$repo_id" "$dll could not be downloaded now ($(said))"
        continue
    }
    if ! "$gh" attestation verify "$dir/$dll" --repo "$repo" --source-ref "refs/tags/$tag" --deny-self-hosted-runners > "$work/err" 2>&1; then
        # gh's own words for an answer, rather than a failure to get one.
        if grep -qiE 'no attestations found|sigstore verification failed|policy verification failed' "$work/err"; then
            leave "$repo" "$dll has no attestation that this repository's own workflow built it from $tag on GitHub's runners"
        else
            keep "$repo" "$repo_id" "$dll's attestation could not be checked now ($(said))"
        fi
        continue
    fi
    sum=$(sha256sum < "$dir/$dll")
    sum=${sum%% *}

    # Listed: the id is this repository's from now on, under the name it has now.
    awk -v id="$id" '$1 != id' "$work/held.txt" > "$work/held.next"
    echo "$id $repo_id $repo" >> "$work/held.next"
    mv "$work/held.next" "$work/held.txt"

    jq -n -c \
        --arg id "$id" --arg name "$name" --arg author "$author" --arg description "$description" \
        --arg repository "https://github.com/$repo" --argjson repo_id "$repo_id" --arg version "$version" \
        --arg manifest "$manifest_url" --arg dll "$dll_url" --arg sha256 "$sum" \
        '{id: $id, name: $name, author: $author, description: $description, repository: $repository, repo_id: $repo_id, version: $version, api: 1, manifest: $manifest, dll: $dll, sha256: $sha256}' \
        >> "$work/entries.jsonl"
done 3< "$work/repos.jsonl"

jq -s --arg generated "$(date -u +%Y-%m-%dT%H:%M:%SZ)" '{version: 1, generated: $generated, plugins: sort_by(.id)}' "$work/entries.jsonl" > "$work/index.json"
jq -R -s 'split("\n") | map(select(length > 0) | split(" ") | {id: .[0], repo_id: (.[1] | tonumber), repository: .[2]}) | sort_by(.id)' "$work/held.txt" > "$work/held.json"
cp "$work/held.json" "$held_ids.new"
mv "$held_ids.new" "$held_ids"
cat "$work/index.json"
