# IFA — agent notes

## Code conventions

- Shape code by job, not by line count: one module does one job a reader can name from its file name. Split a file
  that does two jobs; never cut one job into slices to dodge a limit. CI fails a source file past 1500 lines; a weekly
  Dasks keeper card asks for a design look at files past 800 lines and at big same-prefix file families
  (`tests/file_length.rs`, `file-length-baseline.txt`).
