"""Single writer on the bundle PVC. Only the assets/ subtree is served."""
import filecmp
import fcntl
import json
from pathlib import Path
import shutil
import sys
import time

WEEK = 7 * 86400


def publish(root, key, source=None, now=None, retention=WEEK):
    """Stage an immutable bundle, or mark a verified switch and collect garbage."""
    now = int(time.time()) if now is None else now
    assets = root / "assets"
    assets.mkdir(exist_ok=True)
    manifest = root / "history.json"
    with (root / "publish.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        state = json.loads(manifest.read_text()) if manifest.exists() else {
            "current": None, "previous": None, "bundles": {}
        }
        bundles = state["bundles"]
        if source is not None:
            names = []
            for path in sorted(source.rglob("*")):
                if path.is_symlink() or not (path.is_dir() or path.is_file()):
                    raise ValueError("expected regular assets")
                if path.is_dir():
                    continue
                name = path.relative_to(source).as_posix()
                names.append(name)
                dest = assets / name
                dest.parent.mkdir(parents=True, exist_ok=True)
                if dest.exists():
                    if not filecmp.cmp(path, dest, shallow=False):
                        raise ValueError("immutable asset collision")
                else:
                    tmp = root / "copy.tmp"
                    shutil.copyfile(path, tmp)
                    tmp.replace(dest)
            if not names:
                raise ValueError("empty asset bundle")
            if key in bundles and names != bundles[key]["files"]:
                raise ValueError("bundle changed under one digest")
            # Pending and failed candidates never age the incumbent.
            bundles.setdefault(key, {"files": names, "retired": None})
        else:
            if key not in bundles:
                raise ValueError("bundle was never staged")
            if key != state["current"]:
                state["previous"], state["current"] = state["current"], key
            for bundle, record in bundles.items():
                if bundle == key:
                    record["retired"] = None
                elif record["retired"] is None:
                    record["retired"] = now
            for bundle, record in list(bundles.items()):
                if bundle not in (key, state["previous"]) and now - record["retired"] >= retention:
                    del bundles[bundle]

        tmp = root / "history.tmp"
        tmp.write_text(json.dumps(state))
        tmp.replace(manifest)
        if source is None:
            keep = {name for record in bundles.values() for name in record["files"]}
            for path in assets.rglob("*"):
                if path.is_file() and path.relative_to(assets).as_posix() not in keep:
                    path.unlink()


if __name__ == "__main__":
    publish(Path("/bundles"), sys.argv[2], Path("/input") if sys.argv[1] == "stage" else None,
            retention=int(sys.argv[3]) * 86400 if len(sys.argv) == 4 else WEEK)
