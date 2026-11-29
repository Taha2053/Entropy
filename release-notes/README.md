# Public release notes

One file per public release, named after its tag: `release-notes/vX.Y.Z.md`.

The "Publish public release" workflow posts this file, unchanged, as the release text on
`Taha2053/entropy-releases`. Write it for users: what's new, what's fixed, known issues. Commit
messages never appear publicly.

## Releasing

1. Push the tag to this repository: `git tag -a vX.Y.Z -m "Entropy X.Y.Z" && git push origin vX.Y.Z`.
2. The Release workflow builds both packages and publishes them here (private).
3. Download and test those exact files.
4. Add `release-notes/vX.Y.Z.md` on `main`.
5. Run Actions → "Publish public release" with the tag. It re-publishes the same files (verified
   against `SHA256SUMS`) to the public repository; nothing is rebuilt.

Pre-release tags (`vX.Y.Z-dev1`, `-rc1`, …) stay private; the public workflow refuses them.
