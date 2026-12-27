# Bevan's Font Manager

## Human 
This is meant to be a fairly minimal font manager application. It stores fonts into a database (that can be easily backed up and restored), and installs them onto the operating system.

Most font managers are designer-focused: they aim to support hot loading fonts (to avoid overwhelming the font cache, I believe?), and comparing fonts. We're a bit narrower: install is only onto the OS, there are some minor preview options but they're fairly minimal.

## LLM

A font library manager with a GPUI desktop app.

```sh
cargo run -- -db path/to/fonts.db
```

The library is in `crates/bfm-core` and the app in `crates/bfm-desktop`. Each
module's doc comment says what it does and why; start from the two `lib.rs`
files.

