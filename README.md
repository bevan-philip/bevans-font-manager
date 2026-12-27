# Bevan's Font Manager

A font library manager with a GPUI desktop app.

```sh
cargo run -- -db path/to/fonts.db
```

The library is in `crates/bfm-core` and the app in `crates/bfm-desktop`. Each
module's doc comment says what it does and why; start from the two `lib.rs`
files.

## Verified by hand

On Windows 11, against a copy of the real 886-face library: the window, list
and counts, and the specimen of a face extracted from a 64-face OTC, drawn in
its own weight. The startup error window. Simulated input was not available,
so clicks, drag and drop, dialogs, install and the native file pickers were
not exercised by hand. macOS and Linux have not been run.
