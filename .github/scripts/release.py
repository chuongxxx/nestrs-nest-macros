"""Test and release selected NestRS crates in dependency order."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
from urllib.error import HTTPError
from urllib.request import Request, urlopen

CORE = {"nestrs-common": "packages/common", "nestrs-nest": "packages/core"}


def registry_status(crate, version):
    # All NestRS package names have at least four characters.
    path = f"{crate[:2]}/{crate[2:4]}/{crate}"
    request = Request(
        f"https://index.crates.io/{path}",
        headers={"User-Agent": "nestrs-release (github.com/nestrust)"},
    )
    try:
        with urlopen(request, timeout=30) as stream:
            entries = [json.loads(line) for line in stream]
    except HTTPError as err:
        if err.code == 404:
            return None
        raise
    return next((entry for entry in entries if entry["vers"] == version), None)


def cargo(workspace, *args):
    subprocess.run(["cargo", *args], cwd=workspace, check=True)


def release_workspace(source, stage):
    # Unrelated tools and samples in the source workspace require sibling repos.
    for subdir in CORE.values():
        shutil.copytree(source / subdir, stage / subdir)
        path = stage / subdir / "Cargo.toml"
        # Use the losslessly declared crates.io dependency, not a sibling repo.
        path.write_text(path.read_text().replace(
            'path = "../../../nestrs-nest-macros", ', ''
        ))
        shutil.copy2(source / "LICENSE", stage / subdir / "LICENSE")
    (stage / "Cargo.toml").write_text(
        '[workspace]\nresolver = "3"\nmembers = ["packages/common", "packages/core"]\n'
    )
    return stage


def run(work, names, command):
    for crate in names:
        location = CORE.get(crate, ".")
        manifest = tomllib.loads((work / location / "Cargo.toml").read_text())
        version = manifest["package"]["version"]
        print(f"::group::{crate} {version}", flush=True)
        if command == "verify":
            cargo(work, "test", "-p", crate, "--all-targets", "--all-features")
            if crate == "nestrs-swagger":
                cargo(work, "test", "-p", crate, "--all-targets", "--no-default-features")
        else:
            item = registry_status(crate, version)
            if item:
                if item["yanked"]:
                    raise SystemExit(f"{crate} {version} is yanked; bump the version.")
                print(f"{crate} {version} already exists; skipping.")
            else:
                # For Core this runs after Cargo publishes and indexes Common.
                cargo(work, "publish", "-p", crate, "--dry-run")
                cargo(work, "publish", "-p", crate)
        print("::endgroup::", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["verify", "publish"])
    parser.add_argument("crates", nargs="+")
    args = parser.parse_args()
    source = Path.cwd()
    if any(crate in CORE for crate in args.crates):
        with tempfile.TemporaryDirectory(prefix="nestrs-release-") as tmp:
            work = release_workspace(source, Path(tmp))
            run(work, args.crates, args.command)
    else:
        run(source, args.crates, args.command)


if __name__ == "__main__":
    main()
