#!/usr/bin/env bash
# Tests for the release scripts, .github/scripts/check-release.sh (the tag and the release notes)
# and .github/scripts/package-release.py (the zip install.ps1 reads). Run from anywhere, with bash,
# git and Python 3:
#
#   bash tests/release.tests.sh
#
# Nothing real is touched: every case runs in a folder under target/, and the programs are
# stand-in files. The last case packages this repository's own committed revision, so a release
# that would lack a file install.ps1 needs fails here, in CI, and not on a tag.
set -uo pipefail

cd "$(dirname "$0")/.."
repo_root=$(pwd)
work="target/release-scripts-test"
rm -rf "$work"
mkdir -p "$work"
trap 'rm -rf "$repo_root/$work"' EXIT

# The Python that runs here: `python3` on Linux, `python` on Windows.
py=""
for candidate in python3 python; do
  if "$candidate" -c 'import sys; sys.exit(0 if sys.version_info >= (3, 8) else 1)' >/dev/null 2>&1; then
    py="$candidate"
    break
  fi
done
if [ -z "$py" ]; then
  echo "FAIL: no Python 3.8 or newer on PATH"
  exit 1
fi

# What the checks ask of a zip, in a file so no quoting reaches Python's command line (bash on
# Windows passes quotes through differently). It writes bytes, so Windows adds no carriage returns.
cat > "$work/zip_tools.py" <<'PY'
import hashlib
import sys
import zipfile

command, path = sys.argv[1], sys.argv[2]
out = sys.stdout.buffer
if command == "names":
    out.write(("\n".join(sorted(zipfile.ZipFile(path).namelist())) + "\n").encode())
elif command == "backslashes":
    sys.exit(1 if any("\\" in name for name in zipfile.ZipFile(path).namelist()) else 0)
elif command == "sha256":
    out.write((hashlib.sha256(open(path, "rb").read()).hexdigest() + "\n").encode())
elif command == "extract":
    zipfile.ZipFile(path).extractall(sys.argv[3])
else:
    sys.exit(2)
PY
zip_tool() { "$py" -I "$work/zip_tools.py" "$@"; }

passed=0
failed=0
pass() { passed=$((passed + 1)); echo "ok   $1"; }
flunk() { failed=$((failed + 1)); echo "FAIL $1"; }
check() { # check <name> <command...>: passes when the command succeeds
  local name="$1"
  shift
  if "$@" >/dev/null 2>&1; then pass "$name"; else flunk "$name"; fi
}
refuses() { # refuses <name> <command...>: passes when the command fails
  local name="$1"
  shift
  if "$@" >/dev/null 2>&1; then flunk "$name"; else pass "$name"; fi
}

# A folder to run check-release.sh in: a Cargo.toml with the given workspace version and, unless
# the notes are left out, docs/releases/v<version>.md holding the given text.
make_root() { # make_root <folder> <version> <notes text or ->
  local dir="$work/$1"
  mkdir -p "$dir/docs/releases"
  printf '[workspace]\nmembers = ["crates/a"]\n\n[workspace.package]\nedition = "2021"\nversion = "%s"\nlicense = "AGPL-3.0-only"\n\n[workspace.dependencies]\nwindows = { version = "0.62" }\n' "$2" > "$dir/Cargo.toml"
  if [ "$3" != "-" ]; then printf '%s\n' "$3" > "$dir/docs/releases/v$2.md"; fi
}
run_check() { # run_check <tag> <folder>
  GITHUB_REF_NAME="$1" GITHUB_OUTPUT="$work/outputs" bash .github/scripts/check-release.sh "$work/$2"
}

# --- check-release.sh ---
make_root good 1.2.3 "- Something changed."
: > "$work/outputs"
check "check: the tag v1.2.3 and notes for 1.2.3 pass" run_check v1.2.3 good
check "check: it says the version and that this is no prerelease" grep -qx 'version=1.2.3' "$work/outputs"
check "check: it says this is no prerelease" grep -qx 'prerelease=false' "$work/outputs"
refuses "check: a tag that is not v plus the version fails" run_check v1.2.4 good
refuses "check: a tag without the v fails" run_check 1.2.3 good
refuses "check: no tag fails" run_check "" good

make_root nonotes 1.2.3 -
refuses "check: missing release notes fail" run_check v1.2.3 nonotes
make_root emptynotes 1.2.3 "   "
refuses "check: blank release notes fail" run_check v1.2.3 emptynotes

make_root rc 2.0.0-rc.1 "- A candidate."
: > "$work/outputs"
check "check: a prerelease version passes" run_check v2.0.0-rc.1 rc
check "check: it is marked as a prerelease" grep -qx 'prerelease=true' "$work/outputs"

# Only [workspace.package] counts: a [package] before it with another version is not the one.
mkdir -p "$work/other/docs/releases"
printf '[package]\nname = "x"\nversion = "9.9.9"\n\n[workspace.package]\nversion = "0.5.0"\r\n' > "$work/other/Cargo.toml"
echo "- Notes." > "$work/other/docs/releases/v0.5.0.md"
check "check: only the [workspace.package] version counts, CRLF or not" run_check v0.5.0 other
refuses "check: another section's version is not the release version" run_check v9.9.9 other

mkdir -p "$work/noversion"
printf '[workspace]\nmembers = []\n\n[package]\nversion = "1.0.0"\n' > "$work/noversion/Cargo.toml"
refuses "check: no [workspace.package] version fails" run_check v1.0.0 noversion

# This repository's own Cargo.toml has a version this script can read.
mkdir -p "$work/real/docs/releases"
cp Cargo.toml "$work/real/Cargo.toml"
real_version=$(tr -d '\r' < Cargo.toml | sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"$/\1/p;}')
echo "- Notes." > "$work/real/docs/releases/v$real_version.md"
check "check: this repository's Cargo.toml version (v$real_version) is read" run_check "v$real_version" real

# --- package-release.py, against a small repository of its own ---
fake_repo="$work/repo"
mkdir -p "$fake_repo/relay/src" "$fake_repo/crates/media" "$work/programs"
printf 'param()\r\nWrite-Host install\r\n' > "$fake_repo/install.ps1"
printf '# Prestissimo\n' > "$fake_repo/README.md"
printf 'GNU AFFERO\n' > "$fake_repo/LICENSE"
printf '# Vendored code\n\nFiles under the MPL.\n' > "$fake_repo/crates/media/NOTICE.md"
printf '{"name":"relay"}\n' > "$fake_repo/relay/package.json"
printf 'export default {};\n' > "$fake_repo/relay/src/index.ts"
printf 'SECRET=1\n' > "$fake_repo/relay/.dev.vars.example"
for program in prestissimo prestissimo-engine prestissimo-mcp prestissimo-start; do
  printf 'MZ stand-in for %s\n' "$program" > "$work/programs/$program.exe"
done
git -C "$fake_repo" init -q
git -C "$fake_repo" add -A
git -C "$fake_repo" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -q -m "fake"
# What a checkout leaves lying about, and must never be packaged.
mkdir -p "$fake_repo/relay/node_modules/pkg"
printf 'x\n' > "$fake_repo/relay/node_modules/pkg/index.js"
printf 'SECRET=real\n' > "$fake_repo/relay/.dev.vars"
printf 'changed after the commit\n' > "$fake_repo/README.md"

package() { # package <repo> <out>
  "$py" .github/scripts/package-release.py --repo "$1" --programs "$work/programs" --out "$2" --source-url "https://example.invalid/tree/v1.2.3/crates/media"
}
names_of() { # the zip's names, one a line, sorted
  zip_tool names "$1"
}

check "package: a repository packages" package "$fake_repo" "$work/out"
expected_names=$(printf '%s\n' LICENSE NOTICE-MPL.md README.md install.ps1 prestissimo-engine.exe prestissimo-mcp.exe prestissimo-start.exe prestissimo.exe relay/.dev.vars.example relay/package.json relay/src/index.ts | LC_ALL=C sort)
actual_names=$(names_of "$work/out/prestissimo-windows-x64.zip" | LC_ALL=C sort)
if [ "$actual_names" = "$expected_names" ]; then
  pass "package: the zip holds the four programs, the five files and the tracked relay files, no node_modules, no .dev.vars"
else
  flunk "package: the zip's names are not the expected ones"
  printf 'expected:\n%s\nfound:\n%s\n' "$expected_names" "$actual_names"
fi
check "package: the names use slashes, as Expand-Archive and every unzip read them" zip_tool backslashes "$work/out/prestissimo-windows-x64.zip"

digest=$(zip_tool sha256 "$work/out/prestissimo-windows-x64.zip")
if [ "$(cat "$work/out/prestissimo-windows-x64.zip.sha256")" = "$digest  prestissimo-windows-x64.zip" ]; then
  pass "package: the .sha256 file is \"<lower case sha256>  prestissimo-windows-x64.zip\""
else
  flunk "package: the .sha256 file is not '<sha256>  <name>'"
fi
check "package: the .sha256 file ends in a single newline" test "$(wc -l < "$work/out/prestissimo-windows-x64.zip.sha256" | tr -d ' ')" = 1

# install.ps1 and the other files are the committed bytes (CRLF kept), not the working tree's.
unpacked="$work/unpacked"
mkdir -p "$unpacked"
zip_tool extract "$work/out/prestissimo-windows-x64.zip" "$unpacked"
git -C "$fake_repo" cat-file blob HEAD:install.ps1 > "$work/committed-install.ps1"
check "package: install.ps1 in the zip is the committed one" cmp -s "$unpacked/install.ps1" "$work/committed-install.ps1"
check "package: install.ps1 beside the zip is the one in the zip" cmp -s "$work/out/install.ps1" "$unpacked/install.ps1"
check "package: README.md is the committed one, not the edited working copy" grep -qx '# Prestissimo' "$unpacked/README.md"
check "package: the notice is crates/media/NOTICE.md" grep -q 'Files under the MPL' "$unpacked/NOTICE-MPL.md"
check "package: the notice says where the source is" grep -q 'https://example.invalid/tree/v1.2.3/crates/media' "$unpacked/NOTICE-MPL.md"
check "package: a program in the zip is the built file" cmp -s "$unpacked/prestissimo.exe" "$work/programs/prestissimo.exe"

mv "$work/programs/prestissimo-mcp.exe" "$work/mcp.exe.away"
refuses "package: a missing program fails" package "$fake_repo" "$work/out2"
mv "$work/mcp.exe.away" "$work/programs/prestissimo-mcp.exe"

# A secrets file that git tracks in relay/ is refused, not shipped.
bad_repo="$work/badrepo"
cp -R "$fake_repo" "$bad_repo"
printf 'SECRET=real\n' > "$bad_repo/relay/.dev.vars"
git -C "$bad_repo" add -f relay/.dev.vars
git -C "$bad_repo" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -q -m "tracked secret"
refuses "package: a tracked relay/.dev.vars fails" package "$bad_repo" "$work/out3"

# --- the real repository: its committed revision has everything install.ps1 reads ---
if package "$repo_root" "$work/real-out" > "$work/real-out.log" 2>&1; then
  pass "package: this repository's committed revision packages"
else
  flunk "package: this repository's committed revision does not package"
  cat "$work/real-out.log"
fi
real_names=$(names_of "$work/real-out/prestissimo-windows-x64.zip")
for needed in prestissimo.exe prestissimo-engine.exe prestissimo-mcp.exe prestissimo-start.exe install.ps1 README.md LICENSE NOTICE-MPL.md relay/package.json; do
  if printf '%s\n' "$real_names" | grep -qx "$needed"; then pass "real: the zip holds $needed"; else flunk "real: the zip lacks $needed"; fi
done
# The claude.ai relay runs inside the player: the zip carries no program of its own for it.
if printf '%s\n' "$real_names" | grep -qx 'prestissimo-relay.exe'; then flunk "real: the zip still holds prestissimo-relay.exe"; else pass "real: the zip holds no prestissimo-relay.exe"; fi
if printf '%s\n' "$real_names" | grep -q 'node_modules'; then flunk "real: the zip holds node_modules"; else pass "real: the zip holds no node_modules"; fi
tracked_relay=$(git ls-files relay | LC_ALL=C sort)
zipped_relay=$(printf '%s\n' "$real_names" | grep '^relay/' | LC_ALL=C sort)
if [ "$tracked_relay" = "$zipped_relay" ]; then pass "real: relay/ in the zip is every tracked file under relay/"; else flunk "real: relay/ in the zip is not the tracked files"; fi

echo
echo "$passed passed, $failed failed"
[ "$failed" -eq 0 ]
