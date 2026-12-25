# The Prestissimo mark

`prestissimo-dark-bg.ico` and `prestissimo-light-bg.ico` hold the Prestissimo mark: the Lattice
Labs hexagon lattice and LL monogram in Prestissimo's rose. It is made by Lattice Labs, and all
rights are reserved. It is not under the AGPL-3.0-only licence that covers Prestissimo's code (see
the README's License section), and it is not under the plugin exception either. You may not use it for anything
else without Lattice Labs' permission.

If you fork Prestissimo, replace these two files with your own mark. The program takes whatever
the two files hold (`crates/tui/prestissimo.rc` names them), so nothing else changes.

- `prestissimo-dark-bg.ico` is for a dark taskbar. It is icon resource 1, so the Start menu
  shortcut (`prestissimo.exe,0`) shows it.
- `prestissimo-light-bg.ico` is for a light taskbar. It is icon resource 2.

Each file holds 16, 20, 24, 32, 40, 48, 64 and 256 px images.

## Where it came from

The marks are the `prestissimo/icon/prestissimo-icon-1024-for-dark-bg.svg` and
`prestissimo-icon-1024-for-light-bg.svg` files of
[latticelabs-au/lattice-brand-assets](https://github.com/latticelabs-au/lattice-brand-assets), at
commit `64fd5c6862437190b7eab97dbe0eadbb5425ac75`. That repository stays the one source of the
mark.

`scripts/make-icons.sh` made these files from that commit. It fetches the two SVGs, draws each
size from them with `rsvg-convert` and packs the sizes with ImageMagick. Run it again with a new
commit to take a changed mark:

```sh
bash scripts/make-icons.sh <commit> > icons.tar
tar -xf icons.tar -C assets/icon
```

The images are made once and committed. Nothing draws them at build time or at run time.
