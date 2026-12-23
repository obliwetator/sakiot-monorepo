"""No cluster, network, database, secret files or external Python packages."""
from copy import deepcopy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import assets
import plan
import preview
import resources as r

SHA = "a" * 40
OWNER = "b" * 64
LEDGER = {"00000000000000_baseline.sql": "f" * 96}
HASHES = {k: str(i) * 64 for i, k in enumerate(plan.COMPONENTS)}
RELEASE: dict = dict(sha=SHA, images={k: "sha256:" + v for k, v in HASHES.items()},
               revisions={k: SHA for k in HASHES}, migrations={"00000000000000": "f" * 96})


class Contracts(unittest.TestCase):
    def test_fixed_inputs(self):
        for slot in ("", "-", "-one", "one-", "a" * 33, "main/..", "one_two", "a;id", "a\n"):
            with self.assertRaises(ValueError):
                preview.Slot(slot, OWNER)
        for field, key, value in [
            ("images", "bot", "sha256:" + OWNER),
            ("images", "web", "docker.io/web:latest"),
            ("images", "migrate", "sha256:" + OWNER + "\n"),
            ("revisions", "frontend", "branch"),
            ("migrations", "1); DROP TABLE t", "f" * 96),
            ("migrations", "00000000000000", "'"),
        ]:
            bad = deepcopy(RELEASE)
            bad[field][key] = value
            with self.assertRaises(ValueError):
                r.validate(bad)
        r.validate(RELEASE)

    def test_slot_uses_shared_rollout_with_preview_images(self):
        slot = preview.Slot("one", OWNER)
        slot.surge = False
        with (patch.object(slot, "task") as task, patch.object(slot, "app") as app,
              patch.object(slot, "verify") as verify, patch.object(slot, "check_route")):
            slot.rollout(RELEASE, "attempt")
        self.assertEqual([c.args[0] for c in task.call_args_list], ["stage", "commit"])
        self.assertEqual([c.args[0] for c in verify.call_args_list], ["web", "frontend"])
        web = app.call_args_list[0].kwargs["obj"]["spec"]
        self.assertEqual(web["strategy"]["type"], "Recreate")
        self.assertIn("/sakiot-preview-web@", web["template"]["spec"]["containers"][0]["image"])

    def test_scoped_templates(self):
        web, frontend = [r.deployment(k, RELEASE, "one") for k in r.PORTS]
        for obj in [web, frontend, *[r.job(k, RELEASE, "test") for k in ("migrate", "stage", "commit")]]:
            spec = obj["spec"]["template"]["spec"]
            self.assertFalse(spec["automountServiceAccountToken"])
            self.assertEqual(spec["serviceAccountName"], "runtime")
            self.assertNotIn("hostPath", json.dumps(spec))
            for c in spec["containers"] + spec.get("initContainers", []):
                self.assertIn("@sha256:", c["image"])
                self.assertTrue(c["securityContext"]["readOnlyRootFilesystem"])
                self.assertEqual(c["securityContext"]["capabilities"]["drop"], ["ALL"])
                self.assertIn("memory", c["resources"]["limits"])
        self.assertNotIn("secretRef", json.dumps(frontend))
        self.assertNotIn("secretRef", json.dumps(r.job("stage", RELEASE, "test")))
        job = r.job("migrate", RELEASE, "test")["spec"]
        self.assertEqual(job["backoffLimit"], 0)
        self.assertIn("--ignore-missing", job["template"]["spec"]["initContainers"][0]["command"])

    def test_unchanged_templates_keep_their_own_revision(self):
        prior = dict(RELEASE, slot="one", inputs=HASHES)
        for key in plan.COMPONENTS:
            new = plan.select("one", "e" * 40, dict(HASHES, **{key: OWNER}), LEDGER, prior)
            self.assertEqual(new["builds"], [key])
            new["images"][key] = "sha256:" + OWNER
            for name in r.PORTS:
                self.assertEqual(r.deployment(name, RELEASE, "one") == r.deployment(name, new, "one"),
                                 name != key)
        self.assertFalse(plan.select("one", SHA, HASHES, LEDGER, prior)["builds"])
        self.assertEqual(len(plan.select("two", SHA, HASHES, LEDGER, prior)["builds"]), 3)

    def test_manual_frontend_refresh_reuses_unchanged_services(self):
        prior = dict(RELEASE, slot="one", inputs=HASHES)
        result = plan.select("one", OWNER, HASHES, LEDGER, prior, rebuild_frontend=True)
        self.assertEqual(result["builds"], ["frontend"])
        self.assertEqual(result["revisions"], dict(frontend=OWNER, migrate=SHA, web=SHA))
        self.assertEqual(result["images"], {k: RELEASE["images"][k] for k in ("web", "migrate")})
        self.assertEqual(result["inputs"], HASHES)
        changed = plan.select("one", OWNER, dict(HASHES, web=OWNER), LEDGER, prior, rebuild_frontend=True)
        self.assertEqual(changed["builds"], ["frontend", "web"])

    def test_quota_and_connection_admission(self):
        with (tempfile.TemporaryDirectory() as tmp, patch.object(preview, "CONFIG", Path(tmp)),
              patch.object(preview.shutil, "disk_usage") as disk, patch.object(preview, "sql") as sql):
            disk.return_value.free = 20 * 1024**3
            (Path(tmp) / "slots").write_text("1")
            (Path(tmp) / "other-pools").write_text("62")
            sql.return_value = "15"
            self.assertFalse(preview.preflight(1))
            with self.assertRaises(RuntimeError):
                preview.preflight(2)
            (Path(tmp) / "slots").write_text("3")
            with self.assertRaises(RuntimeError):
                preview.preflight(2)
            sql.return_value = "65"
            self.assertTrue(preview.preflight(2))
            self.assertFalse(preview.preflight(3))
            with self.assertRaises(RuntimeError):
                preview.preflight(4)


class Lifecycle(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.slot = preview.Slot("one", OWNER)
        self.slot.path = Path(tmp.name) / "state"
        self.enterContext(patch.object(preview.admission, "ACTIVE", Path(tmp.name) / "active"))
        self.jobs: list = []
        self.ns: list = []
        out = patch("builtins.print")
        out.start()
        self.addCleanup(out.stop)
        self.slot.kube = lambda *args, **kw: json.dumps({"items": self.ns if args[1] == "namespaces" else self.jobs})
        self.slot.app = self.slot.kube
        self.slot.bootstrap = lambda state, exists: None
        self.slot.task = lambda *a: None
        self.slot.rollout = lambda *a: None
        for name, value in (("sql", ""), ("preflight", True)):
            mock = patch.object(preview, name, return_value=value)
            mock.start()
            self.addCleanup(mock.stop)

    def state(self):
        return json.loads(self.slot.path.read_text())

    def test_interrupt_does_not_advance_verified_release(self):
        self.slot.operate("deploy", RELEASE)
        next_release = dict(RELEASE, sha="e"*40)
        with patch.object(self.slot, "task", side_effect=RuntimeError("interrupted")):
            with self.assertRaises(RuntimeError):
                self.slot.operate("deploy", next_release)
        state = self.state()
        self.assertEqual(state["current"], RELEASE)
        self.assertEqual(state["pending"], next_release)
        self.ns.append({"metadata": {"name": self.slot.ns, "labels": {preview.LABEL: OWNER[:32]}}})
        self.jobs.append({"metadata": {"name": "migrate-" + state["attempt"]}})
        with self.assertRaises(RuntimeError):
            self.slot.operate("deploy", RELEASE)
        with self.assertRaisesRegex(RuntimeError, "running Jobs"):
            self.slot.operate("remove")
        with patch.object(self.slot, "task") as task:
            self.slot.operate("deploy", next_release)
            task.assert_called_once_with("migrate", next_release, state["attempt"])
        self.assertEqual(self.state()["previous"], RELEASE)
        self.jobs.clear()
        self.slot.operate("rollback")
        self.assertEqual(self.state()["current"], RELEASE)

    def test_job_completion_needs_a_terminal_condition(self):
        for name in ("Failed", "Complete", "FailureTarget", "SuccessCriteriaMet"):
            job = {"status": {"conditions": [{"type": name, "status": "True"}]}}
            self.assertEqual(preview.job_result(job), name if name in ("Failed", "Complete") else None)
        self.assertIsNone(preview.job_result({}))

    def test_failed_rollout_restores_compatible_release(self):
        self.slot.operate("deploy", RELEASE)
        new = dict(RELEASE, sha="c"*40)
        with patch.object(self.slot, "rollout", side_effect=[RuntimeError(), None]) as apply:
            with self.assertRaises(RuntimeError):
                self.slot.operate("deploy", new)
            self.assertEqual([c.args[0] for c in apply.call_args_list], [new, RELEASE])
        self.assertIsNone(self.state()["pending"])
        self.assertEqual(self.state()["current"], RELEASE)

    def test_failed_schema_change_is_never_auto_reverted(self):
        self.slot.operate("deploy", RELEASE)
        new = dict(RELEASE, migrations={"00000000000001": "c"*96})
        with patch.object(self.slot, "rollout", side_effect=RuntimeError()) as apply:
            with self.assertRaises(RuntimeError):
                self.slot.operate("deploy", new)
            self.assertEqual(apply.call_count, 1)
        self.assertEqual(self.state()["pending"], new)

    def test_removal_will_not_adopt_another_namespace(self):
        self.slot.operate("deploy", RELEASE)
        self.ns.append({"metadata": {"name": self.slot.ns, "labels": {}}})
        with self.assertRaises(RuntimeError):
            self.slot.operate("remove")
        self.assertTrue(self.slot.path.exists())


class Assets(unittest.TestCase):
    def test_expiry_starts_after_switch_and_preserves_rollback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "input"
            source.mkdir()
            keep = root / "assets" / "a.js"
            (source / "common.wasm").write_text("wasm")

            def stage(key, day):
                for old in source.glob("*.js"):
                    old.unlink()
                (source / f"{key}.js").write_text(key)
                assets.publish(root, key, source, day * 86400)

            def switch(key, day):
                assets.publish(root, key, now=day * 86400)

            stage("a", 0)
            switch("a", 0)
            stage("failed", 1)
            stage("b", 45)
            switch("b", 45)
            self.assertTrue(keep.exists())
            switch("a", 55)
            switch("b", 56)
            stage("c", 57)
            switch("c", 57)
            switch("c", 62)
            self.assertTrue(keep.exists())
            switch("c", 63)
            self.assertFalse(keep.exists())
            self.assertTrue((root / "assets/common.wasm").exists())
            self.assertTrue((root / "assets/b.js").exists())
            self.assertFalse((root / "assets/failed.js").exists())
            (source / "common.wasm").write_text("changed")
            with self.assertRaises(ValueError):
                stage("d", 64)
            (source / "common.wasm").unlink()
            (source / "evil").symlink_to(keep)
            with self.assertRaises(ValueError):
                stage("e", 65)
