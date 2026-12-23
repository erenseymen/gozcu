#!/usr/bin/env python3
"""Lists the crates in Cargo.lock for flatpak-builder, which builds without a network.

Run it after changing dependencies: flatpak/cargo-sources.py > flatpak/cargo-sources.json"""
import json
import pathlib
import tomllib

lock = tomllib.loads((pathlib.Path(__file__).parent.parent / "Cargo.lock").read_text())
out = []
for p in lock["package"]:
    if "checksum" not in p:
        continue
    name, version, sha = p["name"], p["version"], p["checksum"]
    dest = f"cargo/vendor/{name}-{version}"
    out.append({
        "type": "archive",
        "archive-type": "tar-gzip",
        "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
        "sha256": sha,
        "dest": dest,
    })
    out.append({
        "type": "inline",
        "contents": json.dumps({"package": sha, "files": {}}),
        "dest": dest,
        "dest-filename": ".cargo-checksum.json",
    })
out.append({
    "type": "inline",
    "contents": '[source.vendored]\ndirectory = "cargo/vendor"\n\n[source.crates-io]\nreplace-with = "vendored"\n',
    "dest": "cargo",
    "dest-filename": "config.toml",
})
print(json.dumps(out, indent=1))
