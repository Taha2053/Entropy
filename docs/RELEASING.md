# Releasing Entropy

Releases are built by GitHub Actions (`.github/workflows/release.yml`, which calls
`.github/workflows/tauri-package.yml`). The Ubuntu `.deb` is built on `ubuntu-24.04` runners
(`scripts/ci/build-tauri-linux.sh`, then `scripts/test-tauri-deb-clean.sh`). The Windows engine
stage is prepared on Linux (`scripts/ci/build-tauri-windows-stage.sh`) and the NSIS installer is
built natively on a `windows-2022` runner (`scripts/build-tauri-windows.py`); Wine is not used.

## Cutting a release

1. Make sure `dev` is green in the **CI** workflow.
2. Merge `dev` into `main` (pull request or `git merge`), and push `main`. Wait for CI on `main`.
3. Tag the merge commit. The tag is `v` + version; a `-` makes it a prerelease:
   `git tag v0.2.0` (or `v0.2.0-rc.1`).
4. Push the tag: `git push origin v0.2.0`.
5. Watch **Actions → Release**. Jobs: `package` (the reusable Tauri package workflow: `linux-deb` builds the `.deb` and runs the
   clean-install check; `windows-stage` and `windows-installer` build `entropy-tauri_<version>_x64-setup.exe`),
   then `publish`.
6. `publish` creates the GitHub release (a tag containing `-` is marked a pre-release) with both installers and `SHA256SUMS`. Verify the checksums
   against the values printed in the build logs.

## Test builds (no release)

Actions → Release → *Run workflow*, pick the branch, optionally set `version`
(default: Cargo version + `-ci.<run number>`). This builds both installers and uploads them as workflow
artifacts only. `publish` never runs without a `v*` tag.

## If a release fails

- Fix on `dev`, merge to `main`, then move the tag: `git tag -d v0.2.0 && git push origin :refs/tags/v0.2.0`,
  re-tag the new commit and push. If a release was already created, delete it first
  (`gh release delete v0.2.0 --yes`).
- Re-run a failed job from the Actions UI for transient download failures; engines and the MSYS2 sysroot
  are checksum-verified, so a checksum error means a lock file in `packaging/` is stale — do not bypass it.
- Use a workflow_dispatch test build to iterate without tagging.

## Minutes budget (private repository)

Private repos get about 2000 free Linux minutes per month; Windows runners count 2x, so the Windows
engine stage is prepared on Linux and only the installer build runs on Windows. A full release is
roughly the `linux-deb` + `windows-stage` + `windows-installer` job durations (see the run summary), and CI
runs on every push/PR. Download and cargo caches (`ENTROPY_CACHE_DIR`, rust-cache) are keyed on the lock
files; concurrent CI runs for the same ref are cancelled. Prefer one workflow_dispatch test build before
tagging, not many.
