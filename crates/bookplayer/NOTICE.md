# Third-party code

`src/sonic.rs` is a Rust port of Sonic, the speech speed-change library by Bill Cox
(<https://github.com/waywardgeek/sonic>, file `sonic.c`). ExoPlayer's `SonicAudioProcessor` uses
the same algorithm.

    Sonic library
    Copyright 2010
    Bill Cox
    This file is part of the Sonic Library.

    This file is licensed under the Apache 2.0 license.

The port is under the Apache License, Version 2.0; its text is in `LICENSE-APACHE` next to this
file. Changes from the original:

- Written in Rust instead of C.
- Works on 32-bit float samples throughout instead of 16-bit integers. The test for "no
  difference" in pitch detection keeps the original's threshold of one 16-bit step.
- Speed change only: the pitch, rate, volume and chord pitch stages are left out.
- `flush` counts the silence it adds in the stream's expected play time, so an empty stream
  needs no special case.
- The magnitude difference sum keeps eight running sums so the compiler can vectorise it.

Everything else in this crate is original to prestissimo and, like the rest of the workspace, is
licensed under the GNU Affero General Public License, version 3 only (AGPL-3.0-only).
