"""Select only the production half of the exact catalog recorded by staging."""
import hashlib
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "staging"))
import manifest


def templates():
    files = [HERE / name for name in ("release.py", "production.py", "nginx.conf", "priority.yaml",
                                      "base/kustomization.yaml")]
    return hashlib.sha256(manifest.templates().encode() + b"".join(
        hashlib.sha256(p.read_bytes()).digest() for p in files)).hexdigest()


def validate(value, historical=False):
    if "production" in value:
        raise ValueError("unexpected staging field")
    manifest.validate(value, historical=True)
    if not historical and value["templates"] != templates():
        raise ValueError("production renderer mismatch")
    return value


def bind(candidate, staged):
    validate(candidate)
    manifest.validate(staged)
    if (any(candidate[k] != staged[k] for k in ("sha", "version", "build", "migrations"))
            or any(candidate[k][c] != staged[k][c] for k in ("images", "revisions")
                   for c in ("frontend", "migrate"))
            or manifest.promotion_id(candidate) != staged.get("production")):
        raise ValueError("production candidate differs from verified staging catalog")
    return candidate


def select(data, sha, build, tag):
    staged = manifest.select(data, sha, build)
    if tag != "v" + staged["version"]:
        raise ValueError("tag/version mismatch")
    return bind(manifest.production(data, staged, templates()), staged)


if __name__ == "__main__":
    print(json.dumps(select(json.loads(Path(sys.argv[1]).read_text()), *sys.argv[2:])))
