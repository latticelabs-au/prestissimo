#!/usr/bin/env python3
"""Packages a Prestissimo release: the zip that install.ps1 downloads, and its checksum.

    python .github/scripts/package-release.py --programs target/release --out dist \
        --source-url https://github.com/<owner>/prestissimo/tree/v0.3.0/crates/media

It writes three files to the output folder, the three the release publishes:

- prestissimo-windows-x64.zip, with at its root the four programs, install.ps1, README.md, LICENSE
  and NOTICE-MPL.md, and relay/ holding the claude.ai Worker's source. This is the layout
  install.ps1 reads (Get-PrestissimoRelease, Install-PrestissimoFiles, Get-PrestissimoRelaySource).
- prestissimo-windows-x64.zip.sha256, "<sha256, lower case>  prestissimo-windows-x64.zip".
- install.ps1, the same bytes as the one in the zip.

Everything except the programs comes from the committed revision (HEAD of --repo), through git, so
what a checkout did to line endings or left in a folder (node_modules, a .dev.vars) never reaches
the zip. The relay folder is the files git tracks under relay/, and nothing else.

NOTICE-MPL.md is crates/media/NOTICE.md, which says which files are under the Mozilla Public
License 2.0 and what was changed, with one line added that says where that source is.

Needs Python 3.8 or newer and git; nothing else.
"""

import argparse
import hashlib
import subprocess
import sys
import time
import zipfile
from pathlib import Path

PACKAGE = "prestissimo-windows-x64.zip"
PROGRAMS = ("prestissimo.exe", "prestissimo-engine.exe", "prestissimo-mcp.exe", "prestissimo-relay.exe")
# Taken as they are from the committed revision.
ROOT_FILES = ("install.ps1", "README.md", "LICENSE")
NOTICE_SOURCE = "crates/media/NOTICE.md"
NOTICE_NAME = "NOTICE-MPL.md"
RELAY = "relay"
# What install.ps1 reads the relay folder by: its package.json.
RELAY_MARKER = "relay/package.json"
# install.ps1 never installs these from the relay folder (Test-PrestissimoRelaySkipped), so a
# release that carried one would carry something it never uses, perhaps a secret.
RELAY_SKIPPED_DIRS = ("node_modules", ".wrangler", "dist")


def fail(message):
    print(f"package-release: {message}", file=sys.stderr)
    sys.exit(1)


def git(repo, *args):
    done = subprocess.run(["git", "-C", str(repo), *args], capture_output=True)
    if done.returncode != 0:
        fail(f"git {' '.join(args)} failed: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout


def tracked(repo, folder):
    """(path, blob id) of every file git tracks under `folder` in HEAD; only regular files."""
    listing = git(repo, "ls-tree", "-r", "-z", "HEAD", "--", folder)
    files = []
    for entry in filter(None, listing.split(b"\0")):
        meta, _, path = entry.partition(b"\t")
        mode, kind, blob = meta.decode().split()
        path = path.decode("utf-8")
        if kind != "blob" or mode not in ("100644", "100755"):
            fail(f"{path} is not a regular file (mode {mode}); a link or a submodule does not belong in a release.")
        files.append((path, blob))
    return sorted(files)


def blob(repo, path):
    return git(repo, "cat-file", "blob", f"HEAD:{path}")


def relay_skipped(path):
    """Whether install.ps1 would leave this relay path out; the same rule as Test-PrestissimoRelaySkipped."""
    for part in path.split("/")[1:]:
        if part in RELAY_SKIPPED_DIRS:
            return True
        if part.endswith(".example"):
            continue
        if part == ".dev.vars" or part.startswith(".dev.vars.") or part == ".env" or part.startswith(".env."):
            return True
    return False


def commit_time(repo):
    """The committed revision's time, as the zip's file time for what comes from git."""
    seconds = int(git(repo, "log", "-1", "--format=%ct", "HEAD").decode().strip())
    t = time.gmtime(max(seconds, 315532800))  # a zip cannot hold a time before 1980
    return (t.tm_year, t.tm_mon, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)


def add_bytes(archive, name, data, when):
    info = zipfile.ZipInfo(name, when)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    archive.writestr(info, data, compresslevel=9)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--programs", required=True, help="the folder holding the four built programs (target/release)")
    parser.add_argument("--out", required=True, help="the folder to write the zip, its checksum and install.ps1 to")
    parser.add_argument("--source-url", required=True, help="where the MPL-2.0 source of this release is, for NOTICE-MPL.md")
    parser.add_argument("--repo", default=".", help="the repository; its HEAD is what is packaged (default: the current folder)")
    args = parser.parse_args()

    repo = Path(args.repo)
    programs = Path(args.programs)
    out = Path(args.out)

    missing = [name for name in PROGRAMS if not (programs / name).is_file()]
    if missing:
        fail(f"{', '.join(missing)} missing in {programs}. Build first: cargo build --release --workspace")

    when = commit_time(repo)
    relay_files = tracked(repo, RELAY)
    if not any(path == RELAY_MARKER for path, _ in relay_files):
        fail(f"{RELAY_MARKER} is not committed; install.ps1 finds the relay Worker by it.")
    bad = [path for path, _ in relay_files if relay_skipped(path)]
    if bad:
        fail(f"git tracks files in relay/ that install.ps1 never installs: {', '.join(bad)}")

    notice = blob(repo, NOTICE_SOURCE).decode("utf-8").rstrip()
    notice += f"\n\nThe source of these MPL-2.0 files, as in this release: {args.source_url}\n"

    out.mkdir(parents=True, exist_ok=True)
    zip_path = out / PACKAGE
    if zip_path.exists():
        zip_path.unlink()

    expected = list(PROGRAMS) + list(ROOT_FILES) + [NOTICE_NAME] + [path for path, _ in relay_files]
    install_script = blob(repo, "install.ps1")
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for name in PROGRAMS:
            archive.write(programs / name, name, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        for name in ROOT_FILES:
            add_bytes(archive, name, install_script if name == "install.ps1" else blob(repo, name), when)
        add_bytes(archive, NOTICE_NAME, notice.encode("utf-8"), when)
        for path, blob_id in relay_files:
            add_bytes(archive, path, git(repo, "cat-file", "blob", blob_id), when)
    (out / "install.ps1").write_bytes(install_script)

    # Read the zip back: it must be sound, hold exactly the expected names (slashes, no folder
    # entries, no duplicates), and nothing install.ps1 would not install.
    with zipfile.ZipFile(zip_path) as archive:
        broken = archive.testzip()
        if broken is not None:
            fail(f"{PACKAGE} is damaged at {broken}.")
        names = archive.namelist()
    if sorted(names) != sorted(expected) or len(set(names)) != len(names):
        fail(f"{PACKAGE} does not hold exactly the expected files.\n  expected: {sorted(expected)}\n  found:    {sorted(names)}")

    digest = hashlib.sha256(zip_path.read_bytes()).hexdigest()
    (out / f"{PACKAGE}.sha256").write_bytes(f"{digest}  {PACKAGE}\n".encode("ascii"))

    print(f"{PACKAGE}: {len(names)} files, {zip_path.stat().st_size} bytes, sha256 {digest}")
    for name in names:
        if not name.startswith(RELAY + "/"):
            print(f"  {name}")
    print(f"  {RELAY}/ ({sum(1 for name in names if name.startswith(RELAY + '/'))} files)")


if __name__ == "__main__":
    main()
