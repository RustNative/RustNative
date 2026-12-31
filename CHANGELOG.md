# Changelog

Each release has a section named after its tag, for example `## v0.1.0`.
`release.yml` uses that section as the release's notes and fails without
it. What a section covers is in `STANDARDS.md`, RLS-2. Until a release is
made, its notes collect under "Unreleased".

## Unreleased

Nothing has been released yet. Who wrote an application against an earlier
state of the repository finds what to change, with the code before and after,
in `docs/migration.md`. Every application meets the first three:

- `Platform::run` takes the application itself: `run(application)` in place of
  `run(&mut application)`. Beside it, `AppIdentity::new` and `with_app_id` check
  the id and need a `?`. `rustnative upgrade --from 0.0` writes both where the
  file shows all of the call.
- A padding, a gap and a bound are `u32`, and a margin is a `Margin`, which may
  be negative.
- Errors have types. No public function answers with a `String` for an error.
- The minimum supported Rust version is 1.91 (it was 1.85): a project made by
  `rustnative new` declares it, and `rustnative doctor` checks it.
