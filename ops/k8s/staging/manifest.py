"""The CI and installed sides share this small, data-only release contract."""
import hashlib
import json
from pathlib import Path
import re
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "images"))
sys.path.insert(0, str(HERE.parent / "preview"))
import catalog
import resources as r

REGISTRY = "ghcr.io/obliwetator/sakiot-monorepo"
COMPONENTS = ("bot", "web", "frontend", "migrate")


def templates():
    # A host update is needed only when the renderer or its inputs change.
    root = HERE.parent
    files = [HERE / name for name in ("manifest.py", "staging.py", "nginx.conf")]
    files += [root / name for name in ("shadow/shadow.py", "preview/assets.py",
                                       "preview/resources.py", "preview/preview.py")]
    for base in (HERE / "base", root / "preview/base"):
        files.extend(sorted(base.glob("*.yaml")))
    return hashlib.sha256(b"".join(hashlib.sha256(p.read_bytes()).digest() for p in files)).hexdigest()


def validate(release, *, historical=False):
    if set(release) != {"sha", "images", "revisions", "migrations", "version", "templates", "build"}:
        raise ValueError("unexpected staging release fields")
    if (not re.fullmatch("[a-f0-9]{64}", release["templates"])
            or (not historical and release["templates"] != templates())
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", release["version"])
            or not re.fullmatch("[0-9]{1,20}", release["build"])):
        raise ValueError("invalid release or installed staging templates differ")
    base = {k: release[k] for k in ("sha", "migrations")}
    for key in ("images", "revisions"):
        fields = release[key]
        if set(fields) != set(COMPONENTS):
            raise ValueError("incomplete component set")
        base[key] = {k: v for k, v in fields.items() if k != "bot"}
    r.validate(base)
    if (not re.fullmatch("sha256:[0-9a-f]{64}", release["images"]["bot"])
            or not re.fullmatch("[0-9a-f]{40}", release["revisions"]["bot"])):
        raise ValueError("invalid bot reference")
    return release


def select(data, sha, build):
    catalog.validate(data, REGISTRY)
    stage = data["environments"]["staging"]
    ledger = {p.split("_")[0]: h for p, h in stage["migrations"].items()}
    if stage["revision"] != sha or len(ledger) != len(stage["migrations"]):
        raise ValueError("stale staging catalog or duplicate migration")
    parts = stage["components"]
    return validate(dict(sha=sha, version=stage["version"], templates=templates(), build=build,
                         migrations=ledger, images={k: parts[k]["digest"] for k in COMPONENTS},
                         revisions={k: parts[k]["revision"] for k in COMPONENTS}))


if __name__ == "__main__":
    print(json.dumps(select(json.loads(Path(sys.argv[1]).read_text()), sys.argv[2], sys.argv[3])))
