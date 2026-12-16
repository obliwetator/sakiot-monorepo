"""CI only. Reuse component digests from a successful preview on this branch."""
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "images"))
import catalog

COMPONENTS = ("frontend", "migrate", "web")


def select(slot, revision, hashes, checksums, previous, *, rebuild_frontend=False):
    migrations = {path.split("_")[0]: checksum for path, checksum in checksums.items()}
    if not migrations or len(migrations) != len(checksums):
        raise ValueError("missing or duplicate migrations")
    images, revisions, builds = {}, {}, []
    for key in COMPONENTS:
        force = key == "frontend" and rebuild_frontend
        if not force and previous.get("slot") == slot and previous.get("inputs", {}).get(key) == hashes[key]:
            images[key] = previous["images"][key]
            revisions[key] = previous["revisions"][key]
        else:
            builds.append(key)
            revisions[key] = revision
    return dict(slot=slot, sha=revision, images=images, revisions=revisions,
                inputs={key: hashes[key] for key in COMPONENTS},
                migrations=migrations, builds=builds)


if __name__ == "__main__":
    prior = Path("prior/release.json")
    _, hashes, checksums = catalog.inputs()
    previous = json.loads(prior.read_text()) if prior.is_file() else {}
    print(json.dumps(select(os.environ["SLOT"], os.environ["GITHUB_SHA"], hashes, checksums, previous,
                            rebuild_frontend=os.environ.get("REBUILD_FRONTEND") == "true")))
