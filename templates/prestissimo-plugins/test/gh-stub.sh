#!/usr/bin/env bash
# Stands in for gh in the dry run (dry-run.sh). It answers each call build-index.sh makes from
# test/fixture, and fails any other call, so a call the script should not make shows:
#
#   gh api -X GET search/repositories -f q=topic:prestissimo-plugin -f per_page=100 --paginate
#                                     search.json, two pages back to back, as --paginate gives
#   gh api repos/<owner>/<repo>       repos/<owner>/<repo>/repo.json
#   gh api repos/<owner>/<repo>/releases/latest
#                                     repos/<owner>/<repo>/release.json, or Not Found
#   gh release download <tag> --repo <owner>/<repo> --pattern <file> --output <path>
#                                     repos/<owner>/<repo>/assets/<file>, when <tag> is the release's
#   gh attestation verify <file> --repo <owner>/<repo> --source-ref <ref> --deny-self-hosted-runners
#                                     passes only when repos/<owner>/<repo>/attested has a line
#                                     "<the file's SHA-256> <ref>"
#
# FIXTURE names the fixture folder. FAIL, when set, holds patterns, one a line, matched against
# the call's arguments ("api repos/alice/*"): a call that matches fails as a server error would,
# "HTTP 502", so the dry run can show what the script does when GitHub stumbles.

set -euo pipefail

fixture=${FIXTURE:?names the fixture folder}

while IFS= read -r pattern; do
    [ -n "$pattern" ] || continue
    # shellcheck disable=SC2053 # the pattern is a glob on purpose
    if [[ "$*" == $pattern ]]; then
        echo "gh: Server Error (HTTP 502)" >&2
        exit 1
    fi
done <<< "${FAIL:-}"

unexpected() {
    echo "gh-stub: not expected: gh $*" >&2
    exit 64
}

not_found() {
    echo "gh: Not Found (HTTP 404)" >&2
    exit 1
}

# The fixture file for a repository, or Not Found.
file_of() {
    [ -f "$fixture/repos/$1" ] || not_found
    printf '%s\n' "$fixture/repos/$1"
}

case "${1:-} ${2:-}" in
    "api -X")
        [ "$*" = "api -X GET search/repositories -f q=topic:prestissimo-plugin -f per_page=100 --paginate" ] || unexpected "$@"
        cat "$fixture/search.json"
        ;;
    "api repos/"*)
        [ $# -eq 2 ] || unexpected "$@"
        path=${2#repos/}
        case $path in
            */*/releases/latest) cat "$(file_of "${path%/releases/latest}/release.json")" ;;
            */*/*) unexpected "$@" ;;
            */*) cat "$(file_of "$path/repo.json")" ;;
            *) unexpected "$@" ;;
        esac
        ;;
    "release download")
        [ $# -eq 9 ] && [ "$4" = --repo ] && [ "$6" = --pattern ] && [ "$8" = --output ] || unexpected "$@"
        tag=$3 repo=$5 name=$7 output=$9
        release=$(file_of "$repo/release.json")
        grep -q "\"tag_name\": \"$tag\"" "$release" || not_found
        [ -f "$fixture/repos/$repo/assets/$name" ] || {
            echo "no assets match the file pattern" >&2
            exit 1
        }
        cp "$fixture/repos/$repo/assets/$name" "$output"
        ;;
    "attestation verify")
        [ $# -eq 8 ] && [ "$4" = --repo ] && [ "$6" = --source-ref ] && [ "$8" = --deny-self-hosted-runners ] || unexpected "$@"
        file=$3 repo=$5 ref=$7
        sum=$(sha256sum < "$file")
        sum=${sum%% *}
        # Carriage returns aside, should a checkout have added them.
        if [ -f "$fixture/repos/$repo/attested" ] && tr -d '\r' < "$fixture/repos/$repo/attested" | grep -qx "$sum $ref"; then
            echo "Loaded digest sha256:$sum: verification succeeded."
        else
            echo "Error: no attestations found for subject sha256:$sum" >&2
            exit 1
        fi
        ;;
    *)
        unexpected "$@"
        ;;
esac
