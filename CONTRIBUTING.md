# Contributing to DiskWitness

Thanks for helping. Recovery software runs on people's worst day, so the bar is correctness first.

## Rules

- **Sign off every commit** (Developer Certificate of Origin): `git commit -s`.
- **CI must pass**: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` on Windows, Linux and macOS, plus the write-protection test.
- **Two maintainer reviews** for any parser change.
- **Never write to a source.** Only the repair engine may write, and only through the journaled undo path.
- **No panics on bad input.** Damaged metadata is the normal case. Bounds-check every read; cap every loop.
- **AI-drafted parsers are welcome** but need a human review, a fuzz target and golden-image tests before merge.

## Adding a file format (carver)

1. Implement `rx_carve::Carver` in `crates/rx-carve/src/formats.rs` (or a new crate): header patterns, `max_len`, and either `parse` (for streamed formats) or `length` (for formats whose header states the size).
2. Return a length only after the structure validates. A wrong length is worse than no hit.
3. Add a unit test with a minimal valid file and a truncated one.

## Adding a ransomware family

Edit `signatures/ransomware.json`. Include a public source in `refs`. Describe decryptor availability conservatively.
