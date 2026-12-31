# Changelog

Each release has a section named after its tag, for example `## v0.1.0`.
`release.yml` uses that section as the release's notes and fails without
it. What a section covers is in `STANDARDS.md`, RLS-2. Until a release is
made, its notes collect under "Unreleased".

## Unreleased

Nothing has been released yet.

- The minimum supported Rust version is 1.91 (it was 1.85): a project made by
  `rustnative new` declares it, and `rustnative doctor` checks it.
