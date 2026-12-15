#!/usr/bin/env bash
# The index script's dry run: scripts/build-index.sh against test/fixture, through
# test/gh-stub.sh, with nothing reaching GitHub. It checks the index it writes is
# test/expected-index.json (all but the time it was made), and that each repository left out
# says why on stderr.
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

status=0
GH="$here/gh-stub.sh" FIXTURE="$here/fixture" bash "$here/../scripts/build-index.sh" > "$out/index.json" 2> "$out/log.txt" || status=$?
echo "== what build-index.sh said"
cat "$out/log.txt"
echo "=="
if [ "$status" -ne 0 ]; then
    echo "FAIL: build-index.sh stopped with exit code $status."
    exit 1
fi

if diff <(jq -S 'del(.generated)' "$here/expected-index.json") <(jq -S 'del(.generated)' "$out/index.json"); then
    pass "the index is the expected one, its time aside"
else
    fail "the index is not the expected one (above: expected <, written >)"
fi

generated=$(jq -r .generated "$out/index.json")
if [[ $generated =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]]; then
    pass "it says when it was made: $generated"
else
    fail "its time is \"$generated\", not a UTC time"
fi

listed=$(jq '.plugins | length' "$out/index.json")
[ "$listed" = 1 ] && pass "1 plugin listed" || fail "$listed plugins listed, not 1"

# Each case left out, and why.
cases=0
while IFS= read -r line; do
    cases=$((cases + 1))
    if grep -Fqx "$line" "$out/log.txt"; then pass "$line"; else fail "never said: $line"; fi
done <<'CASES'
left out bob/prestissimo-elsewhere: it was not made from the template latticelabs-au/prestissimo-plugin
left out carol/prestissimo-archived: it is archived
left out dave/prestissimo-unattested: unattested.dll has no attestation that this repository's own workflow built it from v1.0.0 on GitHub's runners
left out erin/prestissimo-clock: it is made for plugin API 2, and the list is for API 1
left out frank/prestissimo-mistagged: its tag is v1.0.1, but its manifest says version 1.0.0
left out grace/prestissimo-recent-too: the id recent belongs to alice/prestissimo-recent, made earlier
left out ivan/prestissimo-clock-too: the id clock belongs to erin/prestissimo-clock, made earlier
CASES
said=$(grep -c '^left out ' "$out/log.txt" || true)
[ "$said" = "$cases" ] && pass "$cases left out, and no other" || fail "$said left out, not $cases"

if [ "$failed" -eq 0 ]; then
    echo "PASS: 1 listed, $cases left out with their reasons."
    exit 0
fi
echo "$failed checks failed."
exit 1
