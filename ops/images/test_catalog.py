"""Regression tests for component selection, composition and retention."""

from contextlib import chdir
from copy import deepcopy
from datetime import UTC, datetime, timedelta
from hashlib import sha256, sha384
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import catalog


REGISTRY = "registry.example.test/team/project"
VARIANTS = ["bot-production", "bot-staging", "frontend", "migrate", "web-production", "web-staging"]
BASELINE = "sakiot-db/migrations/00000000000000_baseline.sql"


def verified(request):
    digests = {
        key: "sha256:" + sha256((key + request["environments"]["staging"]["revision"]).encode()).hexdigest()
        for key in request["builds"]
    }
    return catalog.compose(request, digests)


class CandidateTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.enterContext(chdir(directory.name))
        self.paths = set()
        self.workspace("1.0.0")
        self.write(BASELINE, "SELECT 1;\n")
        self.initial = verified(self.plan({}, "a"))

    def write(self, path, data):
        self.paths.add(path)
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        Path(path).write_text(data)

    def workspace(self, version, external="2.0.0"):
        self.write("Cargo.toml", f'''[workspace]
members = ["fbi-agent", "web-server", "ops/sakiot-dev"]
[workspace.package]
version = "{version}"
''')
        self.write("Cargo.lock", f'''version = 4
[[package]]
name = "fbi-agent"
version = "{version}"
[[package]]
name = "web-server"
version = "{version}"
[[package]]
name = "sakiot-dev"
version = "{version}"
[[package]]
name = "dependency"
version = "{external}"
source = "registry+https://example.test"
''')

    def plan(self, previous, revision="b", **options):
        return catalog.plan(previous, REGISTRY, revision * 40, *catalog.inputs(self.paths), **options)

    def test_bootstrap_and_explicit_rebuild(self):
        self.assertEqual(self.plan({})["builds"], VARIANTS)
        self.assertEqual(self.plan(self.initial)["builds"], [])
        self.assertEqual(self.plan(self.initial, rebuild=True)["builds"], VARIANTS)

    def test_scope(self):
        cases = {
            "fbi-agent/src/main.rs": ["bot-staging"],
            "vendor/songbird/src/lib.rs": ["bot-staging"],
            "web-server/src/main.rs": ["web-staging"],
            "sakiot-hls/src/lib.rs": ["web-staging"],
            "sakiot-stage/src/Home.tsx": ["frontend"],
            "sakiot-stage/bun.lock": ["frontend"],
            "scripts/build-dsp.sh": ["frontend"],
            "sakiot-dsp/wasm-bindgen-cli-version": ["frontend"],
            "sakiot-dsp/src/lib.rs": ["frontend", "web-staging"],
            "ops/images/frontend.Dockerfile": ["frontend"],
            "ops/images/nginx.conf": ["frontend"],
            "scripts/sqlx-cli-version": ["migrate"],
            "ops/images/migrate.Dockerfile": ["migrate"],
            "docs/operations.md": [],
            "ops/images/push.sh": [],
            "ops/images/build.sh": ["bot-staging", "frontend", "migrate", "web-staging"],
            "ops/images/new-tool.sh": ["bot-staging", "frontend", "migrate", "web-staging"],
            "scripts/new-input": ["bot-staging", "frontend", "migrate", "web-staging"],
            "unknown/input": ["bot-staging", "frontend", "migrate", "web-staging"],
        }
        for path in ("sakiot-paths/src/lib.rs", "sakiot-storage/src/lib.rs", "sakiot-permissions/src/lib.rs",
                     "sakiot-proto/proto/test.proto", ".sqlx/query.json", "ops/images/services.Dockerfile"):
            cases[path] = ["bot-staging", "web-staging"]
        for path, expected in cases.items():
            with self.subTest(path=path):
                self.write(path, "new")
                self.assertEqual(self.plan(self.initial)["builds"], expected)
                self.paths.remove(path)

    def test_skipped_and_failed_builds_and_deletions(self):
        self.write("web-server/src/lib.rs", "one")
        self.plan(self.initial)  # interrupted, no verified catalog
        self.write("fbi-agent/src/lib.rs", "two")
        retry = self.plan(self.initial, "c")
        self.assertEqual(retry["builds"], ["bot-staging", "web-staging"])
        self.paths.remove("web-server/src/lib.rs")
        self.assertEqual(self.plan(verified(retry), "d")["builds"], ["web-staging"])

    def test_release_uses_production_baseline_and_promotes_shared_digests(self):
        self.write("fbi-agent/src/lib.rs", "one")
        self.write("sakiot-stage/src/App.tsx", "two")
        self.write("sakiot-db/migrations/20261201000000_second.sql", "SELECT 2;")
        staged = verified(self.plan(self.initial))
        self.assertEqual(staged["environments"]["production"], self.initial["environments"]["production"])
        self.workspace("1.1.0")
        release = self.plan(staged, "c")
        self.assertTrue(release["release"])
        self.assertEqual(release["builds"], ["bot-production"])
        result = verified(release)["environments"]
        for key in ("frontend", "migrate"):
            self.assertEqual(result["production"]["components"][key],
                             staged["environments"]["staging"]["components"][key])
        self.assertEqual(result["staging"]["components"]["web"]["revision"], "a" * 40)
        self.assertEqual(result["production"]["components"]["bot"]["revision"], "c" * 40)
        self.assertEqual(result["production"]["schema_head"], "20261201000000_second.sql")

    def test_pure_workspace_bump_and_real_dependency_change(self):
        self.workspace("1.0.1")
        release = self.plan(self.initial)
        self.assertTrue(release["release"])
        self.assertEqual(release["builds"], [])
        self.workspace("1.0.1", external="2.0.1")
        self.assertEqual(self.plan(self.initial)["builds"], [v for v in VARIANTS if v != "migrate"])

    def test_embedded_version_is_significant(self):
        self.write("web-server/src/lib.rs", 'env!("CARGO_PKG_VERSION")')
        self.write("vendor/songbird/src/lib.rs", 'env!("CARGO_PKG_VERSION")')
        before = verified(self.plan({}))
        self.workspace("1.0.1")
        self.assertEqual(self.plan(before)["builds"], ["web-production", "web-staging"])

    def test_migration_only_and_checksum(self):
        self.write(BASELINE, "SELECT 2;\n")
        request = self.plan(self.initial)
        self.assertEqual(request["builds"], ["migrate"])
        checksums = verified(request)["environments"]["staging"]["migrations"]
        self.assertEqual(checksums[Path(BASELINE).name], sha384(b"SELECT 2;\n").hexdigest())

    def test_incomplete_or_wrong_build_rejected(self):
        self.write("sakiot-stage/src/App.tsx", "new")
        for digests in ({}, {"frontend": "latest"}, {"frontend": "sha256:deadbeef"}, {"web-staging": "tag"}):
            with self.assertRaises(ValueError):
                catalog.compose(self.plan(self.initial), digests)
        broken = deepcopy(self.initial)
        broken["environments"]["production"]["components"]["web"]["variant"] = "web-staging"
        with self.assertRaises(ValueError):
            self.plan(broken)

    def test_retention_includes_old_unchanged_and_rollback_images(self):
        old = self.initial["environments"]["staging"]["components"]["web"]
        old["planned_at"] = (datetime.now(UTC) - timedelta(days=45)).isoformat()
        self.write("sakiot-stage/src/App.tsx", "new")
        current = verified(self.plan(self.initial))
        self.assertEqual(current["environments"]["staging"]["components"]["web"], old)
        self.assertIn(old["repository"] + "@" + old["digest"], catalog.pins([current]))
        self.write("web-server/src/lib.rs", "new")
        later = verified(self.plan(current, "c"))
        keep = catalog.pins([self.initial, current, later])
        self.assertEqual(len(keep), 8)
        self.assertIn(old["repository"] + "@" + old["digest"], keep)


if __name__ == "__main__":
    unittest.main()
