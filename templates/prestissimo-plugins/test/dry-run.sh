#!/usr/bin/env bash
# The index script's dry run: scripts/build-index.sh against test/fixture, through
# test/gh-stub.sh, with nothing reaching GitHub. Hour by hour:
#
# 1. The first list. It must be test/expected-index.json (all but the time it was made), each
#    repository left out must say why (among them, each of the template's placeholders left in a
#    manifest), and the ids held after it must be the listed plugins'.
# 2. Alice archives her repository: her plugin leaves the list, but her id stays hers, so grace's
#    plugin with that id is still left out. And ivan, listed first, keeps clock from erin, whose
#    repository is older.
# 3. GitHub fails each of alice's calls in turn (a 502): her entry stays as the last list had
#    it, and grace's plugin is still left out. A repository the last list did not have is left
#    out for now.
# 4. The search fails, or comes back incomplete: the script stops with an error, writes no list
#    and leaves the ids held as they were.
#
#   bash test/dry-run.sh
#
# Needs bash, jq and sha256sum. Exits 0 when every check passes.

set -euo pipefail

# jq.exe on Windows ends lines with CRLF unless told otherwise.
case ${OSTYPE:-} in
    msys* | cygwin*) jq() { command jq -b "$@"; } ;;
esac

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

failed=0
pass() { echo "ok: $*"; }
fail() {
    echo "FAIL: $*"
    failed=$((failed + 1))
}

# Runs build-index.sh as hour $1, against fixture $2, with the last list $3 and the ids held in
# $4 (rewritten), and calls matching FAIL failing. Its list goes to $out/$1.json, what it said to
# $out/$1.log, and its exit code to $out/$1.code.
hour() {
    local status=0
    GH="$here/gh-stub.sh" FIXTURE="$2" INDEX="$3" HELD="$4" FAIL="${FAIL:-}" bash "$here/../scripts/build-index.sh" > "$out/$1.json" 2> "$out/$1.log" || status=$?
    echo "$status" > "$out/$1.code"
    echo "== hour $1: what build-index.sh said (exit code $status)"
    cat "$out/$1.log"
}

# The list $1 without its time.
plain() {
    jq -S 'del(.generated)' "$1"
}

# Checks hour $1 said each line on stdin, and $2 lines in all.
said_lines() {
    local n=0 line
    while IFS= read -r line; do
        n=$((n + 1))
        if grep -Fqx "$line" "$out/$1.log"; then pass "$line"; else fail "hour $1 never said: $line"; fi
    done
    local all
    all=$(wc -l < "$out/$1.log")
    [ "$all" -eq "$2" ] && pass "hour $1 said $2 lines, and no other" || fail "hour $1 said $all lines, not $2"
}

# 1. The first list.
held="$out/held-ids.json"
hour 1 "$here/fixture" "$out/no-index.json" "$held"
[ "$(cat "$out/1.code")" = 0 ] || fail "build-index.sh stopped with exit code $(cat "$out/1.code")."
if diff <(plain "$here/expected-index.json") <(plain "$out/1.json"); then
    pass "the list is the expected one, its time aside"
else
    fail "the list is not the expected one (above: expected <, written >)"
fi
generated=$(jq -r .generated "$out/1.json")
if [[ $generated =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]]; then
    pass "it says when it was made: $generated"
else
    fail "its time is \"$generated\", not a UTC time"
fi
said_lines 1 11 <<'LINES'
left out bob/prestissimo-elsewhere: it was not made from the template latticelabs-au/prestissimo-plugin
left out carol/prestissimo-archived: it is archived
left out dave/prestissimo-unattested: unattested.dll has no attestation that this repository's own workflow built it from v1.0.0 on GitHub's runners
left out erin/prestissimo-clock: it is made for plugin API 2, and the list is for API 1
left out frank/prestissimo-mistagged: its tag is v1.0.1, but its manifest says version 1.0.0
left out grace/prestissimo-recent-too: the id recent belongs to alice/prestissimo-recent, which was listed first
left out judy/prestissimo-borrowed: its manifest names the repository https://github.com/your-github-name/your-plugin-repo, not https://github.com/judy/prestissimo-borrowed
left out kim/prestissimo-terse: its manifest has no description (each a value on one line, in quotes)
left out lee/prestissimo-unrenamed: its manifest keeps the template's id, example: set id to the plugin's own id, and the lib name in Cargo.toml with it
left out mia/prestissimo-anonymous: its manifest keeps the template's author, your-github-name: set author to the author's name or GitHub name
left out nora/prestissimo-vague: its manifest keeps the template's description: set description to one line on what the plugin does
LINES
expected_held='[{"id":"clock","repo_id":1008,"repository":"ivan/prestissimo-clock-too"},{"id":"recent","repo_id":1001,"repository":"alice/prestissimo-recent"}]'
[ "$(jq -c . "$held")" = "$expected_held" ] && pass "the listed plugins hold their ids: erin's clock, never listed, held nothing" || fail "the ids held are $(jq -c . "$held")"
cp "$held" "$out/held-after-1.json"

# 2. Alice archives her repository.
cp -r "$here/fixture" "$out/archived"
jq '.items |= map(if .full_name == "alice/prestissimo-recent" then .archived = true else . end)' "$here/fixture/search.json" > "$out/archived/search.json"
hour 2 "$out/archived" "$out/1.json" "$held"
[ "$(cat "$out/2.code")" = 0 ] || fail "build-index.sh stopped with exit code $(cat "$out/2.code")."
[ "$(jq -c '[.plugins[].id]' "$out/2.json")" = '["clock"]' ] && pass "alice's plugin left the list" || fail "listed: $(jq -c '[.plugins[].id]' "$out/2.json")"
said_lines 2 12 <<'LINES'
left out alice/prestissimo-recent: it is archived
left out grace/prestissimo-recent-too: the id recent belongs to alice/prestissimo-recent, which was listed first
left out erin/prestissimo-clock: the id clock belongs to ivan/prestissimo-clock-too, which was listed first
LINES
[ "$(jq -c . "$held")" = "$expected_held" ] && pass "alice still holds recent" || fail "the ids held are $(jq -c . "$held")"

# 3. GitHub fails each of alice's calls in turn; and kim's, whom the last list did not have.
cp "$out/held-after-1.json" "$held"
n=0
while IFS='|' read -r pattern why; do
    n=$((n + 1))
    FAIL="$pattern"$'\n''api repos/kim/prestissimo-terse' hour "3.$n" "$here/fixture" "$out/1.json" "$held"
    [ "$(cat "$out/3.$n.code")" = 0 ] || fail "build-index.sh stopped with exit code $(cat "$out/3.$n.code")."
    if diff <(plain "$out/1.json") <(plain "$out/3.$n.json") > /dev/null; then
        pass "with \"$pattern\" failing, the list is the last one"
    else
        fail "with \"$pattern\" failing, the list changed"
    fi
    said_lines "3.$n" 12 <<LINES
kept alice/prestissimo-recent as the last list had it: $why (gh: Server Error (HTTP 502))
left out grace/prestissimo-recent-too: the id recent belongs to alice/prestissimo-recent, which was listed first
left out kim/prestissimo-terse: it could not be read from GitHub now (gh: Server Error (HTTP 502))
LINES
    [ "$(jq -c . "$held")" = "$expected_held" ] && pass "the ids held are unchanged" || fail "the ids held are $(jq -c . "$held")"
done <<'CALLS'
api repos/alice/prestissimo-recent|it could not be read from GitHub now
api repos/alice/prestissimo-recent/releases/latest|its latest release could not be read now
release download v1.0.0 --repo alice/prestissimo-recent --pattern manifest.toml *|its manifest.toml could not be downloaded now
release download v1.0.0 --repo alice/prestissimo-recent --pattern recent.dll *|recent.dll could not be downloaded now
attestation verify * --repo alice/prestissimo-recent *|recent.dll's attestation could not be checked now
CALLS

# 4. The search fails, or comes back incomplete.
cp "$out/held-after-1.json" "$held"
FAIL='api -X GET search/repositories *' hour 4 "$here/fixture" "$out/1.json" "$held"
cp -r "$here/fixture" "$out/incomplete"
jq '.incomplete_results = true' "$here/fixture/search.json" > "$out/incomplete/search.json"
hour 5 "$out/incomplete" "$out/1.json" "$held"
for h in 4 5; do
    [ "$(cat "$out/$h.code")" != 0 ] && pass "hour $h stopped with an error" || fail "hour $h did not stop"
    [ ! -s "$out/$h.json" ] && pass "hour $h wrote no list" || fail "hour $h wrote a list"
done
grep -Fqx "The search for repositories failed, so no list was made: gh: Server Error (HTTP 502)" "$out/4.log" && pass "hour 4 said why" || fail "hour 4 did not say why"
grep -Fqx "GitHub's search came back incomplete, so no list was made." "$out/5.log" && pass "hour 5 said why" || fail "hour 5 did not say why"
cmp -s "$held" "$out/held-after-1.json" && pass "the ids held are as they were" || fail "the ids held changed"

if [ "$failed" -eq 0 ]; then
    echo "PASS: 2 listed and 11 left out with their reasons; an archived holder keeps its id; GitHub failing keeps the last entries; a failed search writes nothing."
    exit 0
fi
echo "$failed checks failed."
exit 1
