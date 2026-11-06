# Entropy repository instructions

## Product invariants

- Everything processes locally. No telemetry, account, upload, cloud fallback, or runtime download.
- Preserve originals. Stage beside the destination, validate, then publish without silent overwrite.
- Resolve processing engines only from the private installation bundle. Never search `PATH` and never invoke a shell.
- Unsupported operations must not appear as functional UI.
- Keep `entropy-core` and `entropy-engine` independent of GTK and Linux desktop APIs.
- Treat every file and archive entry as untrusted. Bound reads, memory, concurrency, output, and extraction.
- Keep lossy and lossless behavior explicit in types and UI copy.

## Change discipline

- Read `docs/ARCHITECTURE.md`, `docs/DEPENDENCIES.md`, `docs/DESIGN.md`, and `docs/ACCEPTANCE.md` before changing contracts or UI.
- Reuse the three-crate workspace; do not add layers for hypothetical future platforms.
- Prefer operation-specific enums and typed errors over maps, stringly typed options, or shell command templates.
- Tests assert user-visible behavior and security invariants, not implementation text.
- Do not commit, publish, release, or change bundled component licensing without explicit user authorization.

## Verification

Run formatting once after edits, then workspace check, Clippy with warnings denied, tests, and the changed-path smoke scenario. GUI work requires an actual GTK launch and interaction under a real display or Xvfb. Processing work requires opening the output with an independent validator and checking the source hash. Packaging work requires inspecting package contents and a clean Ubuntu 24.04 run.
