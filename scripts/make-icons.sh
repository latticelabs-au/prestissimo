#!/usr/bin/env bash
# Makes Prestissimo's two icon files from the Lattice Labs brand repo.
#
# Run it on the build machine with the full commit of latticelabs-au/lattice-brand-assets to take
# the marks from. It writes a tar of the two .ico files to stdout; everything else goes to stderr:
#
#   bash scripts/make-icons.sh <brand repo commit> > icons.tar
#   tar -xf icons.tar -C assets/icon
#
# Each .ico holds the sizes Windows asks for at each display scaling: 16, 20, 24, 32, 40, 48, 64
# and 256 px. Every size is drawn from the 1024 px SVG on its own, so a small size is crisp and
# not a shrunken copy of a larger one.
#
# Needs curl, rsvg-convert (librsvg2-bin), convert (imagemagick) and tar. The .ico files are
# committed: nothing rasterises at build time or at run time.
set -euo pipefail

repo="latticelabs-au/lattice-brand-assets"
sizes="16 20 24 32 40 48 64 256"

commit="${1:-}"
if ! [[ "$commit" =~ ^[0-9a-f]{40}$ ]]; then
    echo "usage: make-icons.sh <the full 40 character commit of $repo>" >&2
    exit 2
fi

for tool in curl rsvg-convert convert tar; do
    command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

for bg in dark light; do
    svg="$work/$bg.svg"
    url="https://raw.githubusercontent.com/$repo/$commit/prestissimo/icon/prestissimo-icon-1024-for-$bg-bg.svg"
    curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 --output "$svg" "$url" >&2
    head -c 4 "$svg" | grep -q '^<svg' || { echo "not an SVG: $url" >&2; exit 1; }

    pngs=()
    for size in $sizes; do
        png="$work/$bg-$size.png"
        rsvg-convert --width "$size" --height "$size" --output "$png" "$svg" >&2
        pngs+=("$png")
    done
    # One image to a size, in the order given: the first is what a small view asks for first.
    convert "${pngs[@]}" "$work/prestissimo-$bg-bg.ico" >&2
done

tar --create --file - --directory "$work" \
    --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner \
    prestissimo-dark-bg.ico prestissimo-light-bg.ico
