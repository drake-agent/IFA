# IFA — agent notes

## Code conventions

- Shape code by job, not by line count: one module does one job a reader can name from its file name. Split a file
  that does two jobs; never cut one job into slices to dodge a limit. CI fails a source file past 1500 lines; a weekly
  Dasks keeper card asks for a design look at files past 800 lines and at big same-prefix file families
  (`tests/file_length.rs`, `file-length-baseline.txt`).

## Checks and map

- `scripts/check.sh` is the one check loop for agents, people and CI: `rust` (fmt, clippy, nextest, doctests),
  `app-api` (`node --check` on every app-api module file, then the Node tests), no argument for both. CI's linux,
  macos and app-api jobs call it; windows runs its narrower test scope inline.
- `scripts/check.sh app-api` is a macOS target: its OCR tests need `tesseract` (with `tesseract-lang`) and Python
  Pillow, and CI's macos-latest app-api job runs it. Off macOS, leave it to that job.
- `scripts/check.sh deps` runs `cargo machete` (unused Cargo dependencies); it needs cargo-machete installed, so the
  no-argument run leaves it out and only CI's linux job runs it.
- Dead code is a ratchet: a library `pub` item no other file names (`tests/dead_pub.rs`, `dead-pub-baseline.txt`) and
  an `app-api/lib` export no module outside `app-api/test/` imports (`app-api/test/structure.test.mjs`,
  `app-api/test/dead-exports-baseline.txt`) fail, and so does a baseline line whose item is used or gone. The
  baselines only shrink: `scripts/check.sh baselines` (CI linux job) fails on a line the target branch lacks.
- Layer map: `LAYERS` in `tests/layers.rs`; architecture: `docs/explanation/architecture.md`; the checks themselves:
  `scripts/check.sh` (tested by `tests/check_script.rs`).
