#!/usr/bin/env python3
"""Plan builds from component inputs. Compose candidates only from immutable digests."""

import argparse
from datetime import UTC, datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib

ALL = {"bot", "web", "frontend", "migrate"}
RUST = {"bot", "web", "frontend"}  # the browser ships Rust DSP
SERVICES = {"bot", "web"}
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")


def affected(path):
    """Build scope differs from CI suite scope, especially on release bumps."""
    root = path.split("/")[0]
    if path.startswith("sakiot-db/migrations/") or path in {
        "scripts/sqlx-cli-version", "ops/images/migrate.Dockerfile"
    }:
        return {"migrate"}
    if root == "sakiot-stage" or path.startswith("sakiot-dsp/web/") or path in {
        "sakiot-dsp/package.json", "sakiot-dsp/wasm-bindgen-cli-version", "sakiot-dsp/bun.lock",
        "scripts/build-dsp.sh", "ops/images/frontend.Dockerfile", "ops/images/nginx.conf"
    }:
        return {"frontend"}
    if path.startswith("vendor/songbird/") or root == "fbi-agent":
        return {"bot"}
    if root in {"web-server", "sakiot-hls"}:
        return {"web"}
    if root == "sakiot-dsp":
        return {"web", "frontend"}
    if root in {".sqlx", "sakiot-paths", "sakiot-peaks", "sakiot-permissions",
                "sakiot-process", "sakiot-proto", "sakiot-storage"} or path == "ops/images/services.Dockerfile":
        return SERVICES
    if root in {".cargo", "Cargo.toml", "Cargo.lock"}:
        return RUST
    if path.endswith(".md") or path in {
        "ops/images/catalog.py", "ops/images/test_catalog.py", "ops/images/registry.sh",
        "ops/images/push.sh", "ops/images/smoke.sh", "scripts/check-upstream-pins.sh", "scripts/dev-seed.sql",
        "scripts/install-cargo-deny.sh", "scripts/sqlx-prepare.sh", "scripts/test-vendored-songbird.sh",
    } or path.startswith(("scripts/ci-", "scripts/nextest-", "scripts/cargo-deny-")):
        return set()
    if path.startswith("ops/images/") or path == ".github/workflows/images.yml":
        return ALL
    if root in {
        "docs", "ops", ".github", ".githooks", ".vscode", "LICENSE", "sakiot-db",
        ".gitignore", "clippy.toml", "deny.toml", "compose.dev.yml", "bunfig.toml"
    }:
        return set()
    return ALL


def normalized_cargo(manifest, lock):
    # Only normalize the product version and the matching local package
    # entries. External dependency versions and checksums remain significant.
    package = manifest["workspace"]["package"]
    version = package.pop("version")
    members = {Path(p).name for p in manifest["workspace"]["members"]}
    for item in lock["package"]:
        if "source" not in item and item["name"] in members and item["version"] == version:
            del item["version"]
    return version, {"Cargo.toml": manifest, "Cargo.lock": lock}


def inputs(paths=None):
    version, cargo = normalized_cargo(*(
        tomllib.loads(Path(name).read_text()) for name in ("Cargo.toml", "Cargo.lock")
    ))
    members = tuple(p + "/" for p in cargo["Cargo.toml"]["workspace"]["members"])
    hashes = {component: hashlib.sha256() for component in ALL}
    migrations = {}
    # Use the full tree rather than the immediately preceding push. Failed or
    # superseded workflows cannot make a change disappear from the next plan.
    if paths is None:
        paths = subprocess.check_output(["git", "ls-files", "-z"]).decode().split("\0")
    for path in sorted(filter(None, paths)):
        targets = affected(path)
        if not targets:
            continue
        data = (json.dumps(cargo[path], sort_keys=True).encode()
                if path in cargo else Path(path).read_bytes())
        if path.startswith("sakiot-db/migrations/") and path.endswith(".sql"):
            migrations[Path(path).name] = hashlib.sha384(data).hexdigest()
        # Vendored crates (notably Songbird) embed their own independent version.
        if path.startswith(members) and path.endswith(".rs") and b"CARGO_PKG_VERSION" in data:
            data += version.encode()
        entry = path.encode() + b"\0" + hashlib.sha256(data).digest()
        for target in targets:
            hashes[target].update(entry)
    return version, {key: value.hexdigest() for key, value in hashes.items()}, migrations


def variant(component, environment):
    return f"{component}-{environment}" if component in SERVICES else component


def plan(previous, registry, revision, version, hashes, migrations, rebuild=False):
    old = previous.get("environments", {})
    if previous:
        validate(previous, registry)
    builds = set()
    environments = {}
    planned_at = datetime.now(UTC).isoformat()
    release = rebuild or old.get("production", {}).get("version") != version
    for env in ("staging", "production"):
        if env == "production" and not release:
            environments[env] = old[env]
            continue
        prior = old.get(env, {})
        components = {}
        for name in sorted(ALL):
            key = variant(name, env)
            before = prior.get("components", {}).get(name, {})
            # Shared images at promotion must be exactly the ones staging saw.
            if name not in SERVICES and env == "production":
                components[name] = environments["staging"]["components"][name]
            elif not rebuild and before.get("inputs") == hashes[name]:
                components[name] = before
            else:
                builds.add(key)
                components[name] = dict(repository=f"{registry}/sakiot-{name}", variant=key,
                                        revision=revision, inputs=hashes[name], planned_at=planned_at,
                                        run=os.environ.get("RUN_TAG"))
        environments[env] = dict(version=version, revision=revision, components=components,
                                 migrations=migrations, schema_head=max(migrations))
    return dict(builds=sorted(builds), release=release, registry=registry, environments=environments)


def validate(catalog, registry):
    if catalog.get("format") != 1 or set(catalog["environments"]) != {"staging", "production"}:
        raise ValueError("expected two complete environments in a format 1 catalog")
    for env, manifest in catalog["environments"].items():
        if set(manifest["components"]) != ALL or manifest["schema_head"] != max(manifest["migrations"]):
            raise ValueError(f"incomplete {env} manifest")
        for name, item in manifest["components"].items():
            if item["variant"] != variant(name, env) or item["repository"] != f"{registry}/sakiot-{name}":
                raise ValueError(f"wrong variant or repository for {env} {name}")
            if not DIGEST.fullmatch(item["digest"]):
                raise ValueError("expected an immutable image digest")


def pins(catalogs):
    """Keep every referenced digest, even if a component has not changed in months."""
    return sorted({
        f"{item['repository']}@{item['digest']}"
        for catalog in catalogs
        for manifest in catalog["environments"].values()
        for item in manifest["components"].values()
    })


def compose(request, digests):
    if set(digests) != set(request["builds"]):
        raise ValueError("missing or unexpected build output")
    for env in request["environments"].values():
        for item in env["components"].values():
            if "digest" not in item:
                item["digest"] = digests[item["variant"]]
    result = {"format": 1, "environments": request["environments"],
              "previous": request.get("previous")}
    validate(result, request["registry"])
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="op", required=True)
    select = sub.add_parser("plan")
    select.add_argument("registry")
    select.add_argument("--previous", type=Path)
    select.add_argument("--rebuild", action="store_true")
    finish = sub.add_parser("compose")
    finish.add_argument("directory", type=Path)
    retain = sub.add_parser("pins")
    retain.add_argument("catalogs", type=Path, nargs="+")
    args = parser.parse_args()
    if args.op == "plan":
        previous = json.loads(args.previous.read_text()) if args.previous else {}
        sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        version, hashes, migrations = inputs()
        result = plan(previous, args.registry, sha, version, hashes, migrations, args.rebuild)
        if args.previous and args.previous.with_suffix(".ref").exists():
            result["previous"] = args.previous.with_suffix(".ref").read_text().strip()
    elif args.op == "pins":
        print(*pins(json.loads(p.read_text()) for p in args.catalogs), sep="\n")
        return
    else:
        request = json.loads((args.directory / "plan.json").read_text())
        digests = {p.stem: p.read_text().strip() for p in args.directory.glob("*.digest")}
        result = compose(request, digests)
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
