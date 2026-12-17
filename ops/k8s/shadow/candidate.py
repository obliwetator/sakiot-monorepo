"""Reduce a verified main catalog to the staging digests and ledger for SSH."""
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "images"))
import catalog

REGISTRY = "ghcr.io/obliwetator/sakiot-monorepo"


def select(data, sha):
    catalog.validate(data, REGISTRY)
    stage = data["environments"]["staging"]
    ledger = {path.split("_")[0]: digest for path, digest in stage["migrations"].items()}
    if stage["revision"] != sha or len(ledger) != len(stage["migrations"]):
        raise ValueError("unexpected revision or duplicate migration version")
    entries = {k: stage["components"][k] for k in ("frontend", "web", "migrate")}
    return dict(sha=sha, images={k: v["digest"] for k, v in entries.items()},
                revisions={k: v["revision"] for k, v in entries.items()}, migrations=ledger)


if __name__ == "__main__":
    print(json.dumps(select(json.loads(Path(sys.argv[1]).read_text()), sys.argv[2])))
