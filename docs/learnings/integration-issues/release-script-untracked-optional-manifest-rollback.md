---
title: Release Script Untracked Optional Manifest Staging and Rollback Wipe
category: integration-issues
module: scripts/release.sh
tags: [release, packaging, git, ibus, version-sync]
problem_type: integration-issue
date: 2026-12-09
---

# Release Script Untracked Optional Manifest Staging and Rollback Wipe

## Problem

`scripts/check-versions.sh` and `scripts/release.sh` hardcoded version checks, `sed -i` bumps, and unconditional `git add --` paths for optional in-progress adapter manifests (`adapters/ibus-smartkey/CMakeLists.txt` and `packaging/arch/PKGBUILD-ibus`) that were still untracked on `main`.

## Symptoms

- Running `./scripts/release.sh patch` unconditionally staged untracked `adapters/ibus-smartkey/CMakeLists.txt` and `packaging/arch/PKGBUILD-ibus` into the `chore(release): bump version to 0.4.2` commit (`1c1b27b`) even though the IBus adapter itself was not ready to ship.
- When `release.sh` subsequently aborted during the Debian 12 portable build, its `cleanup()` trap ran `git reset --hard "${PRE_RELEASE_SHA}"`, deleting both newly committed files from disk instead of restoring them as untracked files.
- Reverting the tracked bump files via `git checkout -- ...` after an earlier failed run also left those untracked manifests at `0.4.2`, causing `./scripts/check-versions.sh` to fail with a version mismatch against `0.4.1`.

## What Didn't Work

- Relying on `git checkout -- <paths>` or `release.sh`'s `git reset --hard` rollback to cleanly revert `0.4.2` edits across optional untracked files: `git checkout --` only reverts tracked files, and `git reset --hard` removes any untracked file that was temporarily staged and committed before the failure.

## Solution

1. Guard optional manifest existence in [check-versions.sh](../../../scripts/check-versions.sh) with `if [ -f ... ]; then ... fi` so clean clones without untracked adapters still pass version checks.
2. Guard `sed -i` bumps in [release.sh](../../../scripts/release.sh) with `if [ -f ... ]; then ... fi`.
3. Only `git add` optional manifests inside [release.sh](../../../scripts/release.sh) when they are already tracked by Git (`git -C "${ROOT}" ls-files --error-unmatch "${optional_ibus_file}" >/dev/null 2>&1`), keeping the `chore(release): bump version` commit scoped strictly to tracked manifests.

## Why This Works

Checking `git ls-files --error-unmatch` ensures `release.sh` never promotes an untracked WIP manifest into a release commit. Because untracked files stay out of `CREATED_COMMIT`, `cleanup()`'s `git reset --hard` rollback restores tracked files without touching or deleting untracked working-tree files.

## Prevention

- Whenever adding a new adapter or package manifest to `scripts/check-versions.sh` and `scripts/release.sh`, wrap its version check and `sed -i` bump in `[ -f ... ]` and gate `git add` behind `git ls-files --error-unmatch` until the adapter directory is committed to `main`.

## References

0
