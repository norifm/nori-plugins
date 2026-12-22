#!/usr/bin/env python3
"""Validates plugin crates and packed .noriplugin artifacts in this repository.

    tools/check.py                   check workspace metadata, licenses, files and any packed plugins in dist/
    tools/check.py --require-packed  fail if any workspace plugin is missing its packed dist/<name>-<version>.noriplugin
"""

import json
import pathlib
import subprocess
import sys
import tomllib
import zipfile

import pack

root = pathlib.Path(__file__).resolve().parent.parent
dist = root / "dist"

# Plugins with code from projects that can't be relicensed to MIT: a legacy one from a copyleft project, and one
# with parts under Apache-2.0, whose NOTICE goes into its package.
OTHER_LICENSES = {
    "soundcore": "GPL-3.0-or-later",
    "usb-dac": "MIT AND Apache-2.0",
}


def main():
    require_packed = "--require-packed" in sys.argv
    errors = []

    meta = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
            cwd=root,
        )
    )
    packages = {pkg["name"]: pkg for pkg in meta["packages"]}

    # Every top-level crate directory must be registered in the Cargo workspace.
    for toml_path in sorted(root.glob("*/Cargo.toml")):
        dir_name = toml_path.parent.name
        if dir_name not in packages:
            errors.append(f"{dir_name}: crate directory is not listed in workspace members in Cargo.toml")

    index_id_by_name = {}
    index_name_by_id = {}
    index_file = root / "index.json"
    if index_file.exists():
        index = json.loads(index_file.read_text())
        for entry in index.get("plugins", []):
            source = entry.get("source", "")
            if "/" in source:
                plugin_dir = source.rsplit("/", 1)[1]
                index_id_by_name[plugin_dir] = entry["id"]
                index_name_by_id[entry["id"]] = plugin_dir

    seen_ids = {}

    for name, pkg in sorted(packages.items()):
        manifest_dir = pathlib.Path(pkg["manifest_path"]).parent
        if manifest_dir.parent != root or manifest_dir.name != name:
            errors.append(f"{name}: package must live in directory '{name}/' (found '{manifest_dir.relative_to(root)}')")

        expected_license = OTHER_LICENSES.get(name, "MIT")
        actual_license = pkg.get("license")
        if actual_license != expected_license:
            errors.append(f"{name}: expected license '{expected_license}', got '{actual_license}'")

        readme = manifest_dir / "README.md"
        if not readme.is_file() or not readme.read_text().strip():
            errors.append(f"{name}: missing or empty README.md")

        strings_dir = manifest_dir / "strings"
        en_toml = strings_dir / "en.toml"
        if not en_toml.is_file():
            errors.append(f"{name}: missing strings/en.toml")
        else:
            for toml_file in sorted(strings_dir.glob("*.toml")):
                try:
                    data = tomllib.loads(toml_file.read_text())
                except tomllib.TOMLDecodeError as exc:
                    errors.append(f"{name}: invalid TOML in strings/{toml_file.name}: {exc}")
                    continue
                if toml_file.name == "en.toml":
                    for key in ("name", "about"):
                        if not isinstance(data.get(key), str) or not data[key].strip():
                            errors.append(f"{name}: strings/en.toml must define non-empty '{key}'")

        version = pkg["version"]
        packed = dist / f"{name}-{version}.noriplugin"
        if not packed.is_file():
            if require_packed:
                errors.append(f"{name}: missing packed artifact {packed.relative_to(root)}")
            continue

        with zipfile.ZipFile(packed) as zf:
            if "plugin.wasm" not in zf.namelist():
                errors.append(f"{name}: {packed.name} is missing plugin.wasm")
                continue
            wasm = zf.read("plugin.wasm")

            for notice in ("NOTICE", *(f.name for f in manifest_dir.glob("LICENSE-*"))):
                if (manifest_dir / notice).is_file() and notice not in zf.namelist():
                    errors.append(f"{name}: {packed.name} is missing {notice}")

        try:
            plugin_id, wasm_version, *_ = pack.manifest(wasm)
        except SystemExit as exc:
            errors.append(f"{name}: {exc}")
            continue

        if not plugin_id:
            errors.append(f"{name}: empty plugin ID in manifest")
        if wasm_version != version:
            errors.append(f"{name}: manifest version '{wasm_version}' does not match Cargo.toml '{version}'")

        if plugin_id in seen_ids:
            errors.append(f"{name}: duplicate plugin ID '{plugin_id}' (already used by '{seen_ids[plugin_id]}')")
        else:
            seen_ids[plugin_id] = name

        if name in index_id_by_name and index_id_by_name[name] != plugin_id:
            errors.append(
                f"{name}: published plugin ID changed from '{index_id_by_name[name]}' to '{plugin_id}'"
            )
        if plugin_id in index_name_by_id and index_name_by_id[plugin_id] != name:
            errors.append(
                f"{name}: plugin ID '{plugin_id}' is already published by '{index_name_by_id[plugin_id]}'"
            )

        if not plugin_id.startswith("fm.nori.") and not pkg.get("authors"):
            errors.append(f"{name}: community plugin must set non-empty 'authors' in Cargo.toml")

    if errors:
        for err in errors:
            print(f"error: {err}", file=sys.stderr)
        sys.exit(1)

    print(f"ok: checked {len(packages)} plugins ({len(seen_ids)} packed)")


if __name__ == "__main__":
    main()
