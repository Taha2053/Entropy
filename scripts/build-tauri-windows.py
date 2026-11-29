#!/usr/bin/env python3
"""Build the experimental Tauri-frontend Windows x64 NSIS installer on a native Windows host.

Run on a native Windows machine or GitHub Windows runner with the Rust MSVC toolchain, Visual
Studio C++ build tools, Node/npm, tauri-cli (`cargo install tauri-cli --version =2.12.6
--locked`) and `npm --prefix crates/entropy-tauri/ui ci --ignore-scripts` already done. It is
not a cross-build: Wine and Linux packaging of the Tauri installer are unsupported.

    python scripts/build-tauri-windows.py --stage C:\\path\\engine-stage --version 0.2.0 -o dist-tauri

--stage is the tree produced by scripts/ci/build-tauri-windows-stage.sh (extract its tar first):
engines\\, lib\\ and share\\ beside share\\entropy\\engine-manifest.json. It is re-verified (hashes,
required engines, no symlinks) before anything is built.

What it does:
 1. verify the stage with the runtime's own inventory rules (scripts/tauri_stage.py);
 2. write a Tauri config overlay (in a scratch dir) that names the verified stage trees as
    bundle resources, so the installer lays engines\\, lib\\ and share\\ out beside the executable
    where the runtime finds share\\entropy\\engine-manifest.json, and gives the migration build its
    own product name (install directory, Start menu entry and uninstall key), executable name and
    prerelease-capable version so the installed GTK Entropy is never overwritten;
 3. run `cargo tauri build --bundles nsis` (the base config in crates/entropy-tauri/tauri.conf.json
    holds the per-machine install mode, the WebView2 `skip` policy and the NSIS hook that stops
    the install with a clear message when the WebView2 runtime is missing);
 4. publish entropy-tauri_<version>_x64-setup.exe and its .sha256 into the output directory
    without overwriting anything.

The installer carries no WebView2 bootstrapper and no browser runtime and never downloads one: a
machine without the runtime gets an explicit failure at install time (packaging/tauri/nsis-hooks.nsh).
The installer is per-machine (Program Files), which the runtime's engine-trust check requires.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Dict, List, Optional

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
sys.path.insert(0, str(SCRIPTS))
import tauri_stage  # noqa: E402

TAURI_DIR = ROOT / "crates" / "entropy-tauri"
PRODUCT_NAME = "Entropy Tauri Preview"
MAIN_BINARY = "entropy-tauri"
ARTIFACT = "entropy-tauri_{version}_x64-setup.exe"
CLI_PIN = "=2.12.6"
VERSION_PATTERN = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$")


class BuildError(Exception):
    pass


def resource_map(stage: Path, licenses: Path) -> Dict[str, str]:
    """Absolute source -> install-relative destination for every stage tree."""
    resources: Dict[str, str] = {}
    for tree in tauri_stage.STAGE_TREES:
        source = stage / tree
        if source.is_dir():
            resources[source.as_posix()] = tree
    resources[licenses.as_posix()] = "share/licenses/entropy"
    return resources


def stage_licenses(destination: Path) -> Path:
    destination.mkdir(parents=True)
    for name in tauri_stage.LICENSE_FILES:
        source = ROOT / name
        if not source.is_file():
            raise BuildError(f"license file missing from the repository: {name}")
        shutil.copyfile(source, destination / name)
    return destination


def overlay_config(version: str, resources: Dict[str, str]) -> dict:
    return {
        "productName": PRODUCT_NAME,
        "mainBinaryName": MAIN_BINARY,
        "version": version,
        "bundle": {"targets": ["nsis"], "resources": resources},
    }


def find_installer(target_dir: Path) -> Path:
    candidates = sorted((target_dir / "release" / "bundle" / "nsis").glob("*-setup.exe"))
    if len(candidates) != 1:
        raise BuildError(f"expected exactly one NSIS installer in {target_dir / 'release/bundle/nsis'}, found {len(candidates)}")
    return candidates[0]


def tauri_command(override: Optional[str]) -> List[str]:
    if override:
        return [override]
    if shutil.which("cargo-tauri") is None:
        raise BuildError(f"cargo-tauri not found; install it with: cargo install tauri-cli --version {CLI_PIN} --locked")
    return ["cargo", "tauri"]


def publish_installer(installer: Path, artifact: Path) -> str:
    """Publish the installer and its .sha256 beside each other without replacing or deleting anything.

    Both payloads are staged first in private files created exclusively beside their destinations
    (the checksum is computed from the staged installer copy), both destinations are checked, then
    each is made visible with a no-replace hard link (tauri_stage.publish_staged). The pair is
    deliberately not transactional: if the checksum cannot be published after the installer was,
    the command fails with PartialPublicationError naming the installer and leaves every published
    or competing file exactly as it is. Deleting a published path would risk removing a file
    another writer put there, so the only files ever removed are this call's own staging files."""
    checksum = artifact.with_name(artifact.name + ".sha256")
    staged: List[Path] = []
    try:
        staged_installer = tauri_stage.stage_for_publication(artifact, tauri_stage.copy_filler(installer))
        staged.append(staged_installer)
        digest = tauri_stage.sha256_file(staged_installer)
        staged_checksum = tauri_stage.stage_for_publication(
            checksum, lambda handle: handle.write(f"{digest}  {artifact.name}\n".encode("utf-8"))
        )
        staged.append(staged_checksum)
        for path in (artifact, checksum):
            if path.exists() or path.is_symlink():
                raise tauri_stage.StageError(f"{path} already exists; refusing to overwrite")
        tauri_stage.publish_staged(staged_installer, artifact)
        try:
            tauri_stage.publish_staged(staged_checksum, checksum)
        except tauri_stage.StageError as error:
            raise tauri_stage.PartialPublicationError(
                f"PARTIAL PUBLICATION: the installer was published at {artifact} but {checksum} could not be "
                f"published ({error}). Nothing was removed or replaced; verify {artifact} yourself and treat "
                "this build as failed."
            ) from error
    finally:
        for path in staged:
            tauri_stage.discard_staged(path)
    return digest


def build(stage: Path, version: str, output: Path, target_dir: Path, cargo_tauri: Optional[str], host_check: bool = True) -> Path:
    if host_check and sys.platform != "win32":
        raise BuildError("the Tauri Windows installer is built on a native Windows host; Wine and Linux cross-packaging are unsupported")
    if not VERSION_PATTERN.fullmatch(version):
        raise BuildError(f"bad version: {version}")
    if not (TAURI_DIR / "ui" / "node_modules").is_dir():
        raise BuildError("crates/entropy-tauri/ui/node_modules is missing; run: npm --prefix crates/entropy-tauri/ui ci --ignore-scripts")
    artifact = output / ARTIFACT.format(version=version)
    for path in (artifact, Path(f"{artifact}.sha256")):
        if path.exists() or path.is_symlink():
            raise BuildError(f"{path} exists; refusing to overwrite")

    verified = tauri_stage.verify_stage(stage)
    print(f"engine stage verified: {verified['files']} files, {verified['entries']} manifest entries", file=sys.stderr)
    command = tauri_command(cargo_tauri)

    with tempfile.TemporaryDirectory(prefix="entropy-tauri-win-") as directory:
        scratch = Path(directory)
        licenses = stage_licenses(scratch / "licenses")
        config = scratch / "tauri.package.conf.json"
        config.write_text(json.dumps(overlay_config(version, resource_map(stage, licenses)), indent=2), encoding="utf-8")
        environment = {**os.environ, "CARGO_TARGET_DIR": str(target_dir)}
        subprocess.run(
            [*command, "build", "--ci", "--bundles", "nsis", "--features", "custom-protocol",
             "--config", str(config), "--", "--locked"],
            cwd=TAURI_DIR, env=environment, check=True,
        )
        installer = find_installer(target_dir)
        digest = publish_installer(installer, artifact)
    print(f"{digest}  {artifact}")
    return artifact


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--stage", type=Path, required=True, help="extracted engine stage (engines, lib, share)")
    parser.add_argument("--version", required=True, help="installer version, e.g. 0.2.0 or 0.2.0-ci.5")
    parser.add_argument("-o", "--output-dir", type=Path, required=True)
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target" / "tauri", help="cargo target dir (default target/tauri)")
    parser.add_argument("--cargo-tauri", help="path to a cargo-tauri executable (default: `cargo tauri`)")
    args = parser.parse_args(argv)
    try:
        build(args.stage.resolve(), args.version, args.output_dir.resolve(), args.target_dir.resolve(), args.cargo_tauri)
    except (BuildError, tauri_stage.StageError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as error:
        print(f"error: {' '.join(map(str, error.cmd[:3]))} failed with exit code {error.returncode}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
