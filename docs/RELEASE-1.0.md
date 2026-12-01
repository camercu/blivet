# 1.0 release checklist

Work items to close before cutting 1.0.0, in order. The guiding rule:
1.0 freezes the public API — any change we'd regret making
non-breaking-able must land first.

The API freeze decisions, the full mutants sweep, the API guidelines pass,
and the 2026-07-10 docs review are done. `git log -p -- docs/RELEASE-1.0.md`
holds their notes.

## Before the cut

- [ ] **Green CI on all jobs** on the final pre-release push, including the
      VM smoke tier and the Docker root tests.
- [ ] **Docs current again**: README, SPEC, man page, CLI `--help`, and
      docs.rs on all configured targets, reviewed against behaviour since
      the 2026-07-10 review.

## Release mechanics

- [ ] **Cut 1.0.0 by hand.** Before 1.0.0, `just release` bumps a
      breaking change to the next minor version, so the workflow never
      reaches 1.0. Rewrite the 0.x cases in `scripts/test-release.sh`
      for 1.x, run `cog bump --version 1.0.0` on `main`, push the commit
      and the `v1.0.0` tag, then run the Release workflow by hand with
      `v1.0.0` as the tag. It publishes the crate and the GitHub release.
- [ ] **Write the post-1.0 SemVer policy** into README or
      CONTRIBUTING: breaking = major, MSRV bump policy (currently
      1.85; state whether MSRV bumps are minor or major).

## After the cut

- [ ] Verify crates.io publish, docs.rs build on all configured
      targets, and the GitHub release notes.
- [ ] Announce/update any downstream users on the lockfile-derivation
      and foreground-error behavior changes (0.11.0) plus the 1.0
      error-shape change.
