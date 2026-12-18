"""No network, secrets, sudo or cluster access."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import candidate
import shadow
from shadow import preview, r
import assets

SHA = "a" * 40
RELEASE = dict(sha=SHA, images={k: "sha256:" + str(i) * 64 for i, k in enumerate(("web", "frontend", "migrate"))},
               revisions={k: "b" * 40 for k in ("web", "frontend", "migrate")},
               migrations={"00000000000000": "c" * 96})
ENV = dict(DATABASE_URL="postgres://sakiot_staging:pass@localhost/sakiot_staging", PORT="8901",
           SAKIOT_DATA_DIR=str(shadow.MEDIA), DB_MAX_CONNECTIONS="8", DEV_ACCOUNT_ID="1",
           DEV_LOGIN_SECRET="test", JWT_ACCESS_SECRET="access", JWT_REFRESH_SECRET="refresh",
           SAKIOT_MEDIA_ARCHIVE_ENABLED="0", DISCORD_TOKEN="secret", DISCORD_TOKEN_RELEASE="secret",
           BACKUP_DATABASE_URL="secret",
           FBI_AGENT_REGISTRY_SECRET="secret", SAKIOT_MEDIA_S3_ACCESS_KEY_ID="secret")


class Contracts(unittest.TestCase):
    def test_settings_are_allowlisted(self):
        values = shadow.settings(ENV, "172.18.0.1")
        self.assertNotIn("secret", values.values())
        self.assertEqual(values["DATABASE_URL"], "postgres://sakiot_staging:pass@172.18.0.1/sakiot_staging")
        with self.assertRaises(RuntimeError):
            shadow.settings(dict(ENV, SAKIOT_MEDIA_ARCHIVE_ENABLED="1"), "172.18.0.1")
        for key, value in [("DB_MAX_CONNECTIONS", "20"), ("PORT", "8900"), ("SAKIOT_DATA_DIR", "/data"),
                           ("DATABASE_URL", ENV["DATABASE_URL"] + "?host=other"),
                           ("DATABASE_URL", ENV["DATABASE_URL"].replace("staging", "production"))]:
            with self.assertRaises(RuntimeError):
                shadow.settings(dict(ENV, **{key: value}), "172.18.0.1")

    def test_collector_requires_private_publish_and_narrow_egress(self):
        stack = shadow.Shadow()
        binding = '[{"HostIp":"172.18.0.1","HostPort":"4317"}]'
        with patch.object(preview, "run", return_value=binding + " 172.18.0.3") as inspect:
            stack.collector = shadow.collector_address()
            for bad in ("null 172.18.0.3", binding.replace("172.18.0.1", "127.0.0.1") + " 172.18.0.3",
                        binding + " 10.0.0.5"):
                inspect.return_value = bad
                with self.assertRaises(RuntimeError):
                    shadow.collector_address()
        spec = stack.collector_policy()["spec"]
        self.assertEqual(spec["podSelector"], {"matchLabels": {"app": "web"}})
        self.assertEqual(spec["egress"], [{
            "to": [{"ipBlock": {"cidr": "172.18.0.1/32"}}, {"ipBlock": {"cidr": "172.18.0.3/32"}}],
            "ports": [{"protocol": "TCP", "port": 4317}],
        }])

    def test_archive_probe_is_pod_local_and_keeps_diagnostics_private(self):
        with patch.object(preview, "run", return_value="archive HEAD and Ogg range verified") as run, \
                patch("builtins.print"):
            shadow.verify_archive(ENV, "web-new")
            run.assert_not_called()
            enabled = dict(ENV, SAKIOT_MEDIA_ARCHIVE_ENABLED="on")
            shadow.verify_archive(enabled, "web-new")
            run.assert_called_once_with(["kubectl", "-n", "staging-shadow", "exec", "web-new",
                                         "-c", "web", "--", "/usr/local/bin/web_server", "media", "probe"],
                                        sensitive=True)
            run.return_value = ""
            with self.assertRaises(RuntimeError):
                shadow.verify_archive(enabled, "web-new")

    def test_metrics_must_belong_to_the_current_pod(self):
        result = dict(data=dict(result=[dict(metric=dict(service_instance_id="web-old:8902:1"),
                                            value=[1, "1"])]))
        with patch.object(preview, "run", return_value=json.dumps(result)) as run:
            with self.assertRaises(RuntimeError):
                shadow.verify_metrics(RELEASE, "web-new")
            with patch("builtins.print"):
                shadow.verify_metrics(RELEASE, "web-old")
            self.assertIn('release_id="' + RELEASE["revisions"]["web"] + '"', run.call_args.args[0][-1])

    def test_reserved_preview_capacity_and_extra_drains(self):
        with (tempfile.TemporaryDirectory() as tmp, patch.object(preview, "CONFIG", Path(tmp)),
              patch.object(preview, "run") as units, patch.object(preview, "sql") as sql):
            (Path(tmp) / "slots").write_text("1")
            (Path(tmp) / "other-pools").write_text("62")
            units.return_value = "sakiot-fbi-agent@prod.service active\nsakiot-staging-fbi-agent@stage.service active"
            sql.return_value = "t"
            shadow.capacity()
            self.assertIn("greatest(74,", sql.call_args.args[0])
            sql.return_value = "f"
            with self.assertRaisesRegex(RuntimeError, "budget"):
                shadow.capacity()
            units.return_value += "\nsakiot-staging-fbi-agent@older.service active"
            with self.assertRaisesRegex(RuntimeError, "one systemd bot"):
                shadow.capacity()
            (Path(tmp) / "slots").write_text("2")
            with self.assertRaisesRegex(RuntimeError, "recalculate"):
                shadow.capacity()

    def test_exact_checksums_including_zero(self):
        row = "0|" + "c" * 96 + "|t"
        with patch.object(preview, "run", return_value=row) as sql:
            shadow.check_ledger(RELEASE)
            self.assertIn("BEGIN READ ONLY", sql.call_args.args[1])
            for actual in ("", row[:-1] + "f", row.replace("c", "f"), row + "\n1|other|t"):
                sql.return_value = actual
                with self.assertRaises(RuntimeError):
                    shadow.check_ledger(RELEASE)

    def test_only_shadow_data_and_images(self):
        stack = shadow.Shadow()
        stack.uid, stack.gid, stack.collector, stack.config_revision = 123, 456, "172.18.0.3", SHA
        for task in ("migrate", "seed", "remove"):
            with self.assertRaises(ValueError):
                stack.job(task, RELEASE, "attempt")
        for name in ("frontend", "web", "stage", "commit"):
            obj = stack.deployment(name, RELEASE) if name in r.PORTS else stack.job(name, RELEASE, "attempt")
            pod = obj["spec"]["template"]["spec"]
            self.assertFalse(pod["automountServiceAccountToken"])
            self.assertNotIn("sakiot-preview", json.dumps(obj))
            self.assertNotIn("hostPath", json.dumps(obj))
            if name in ("stage", "commit"):
                self.assertEqual(pod["containers"][0]["command"][-1], "30")
            if name != "web":
                self.assertNotIn("secretRef", json.dumps(obj))
                continue
            self.assertNotIn("fsGroup", pod["securityContext"])
            self.assertEqual(pod["securityContext"]["runAsUser"], 123)
            web = pod["containers"][0]
            env = {k["name"]: k["value"] for k in web["env"]}
            self.assertEqual(env["SAKIOT_LOADTEST_ENABLED"], "false")
            self.assertEqual(env["RELEASE_ID"], "b" * 40)
            self.assertEqual(env["DB_MAX_CONNECTIONS"], "8")
            self.assertEqual(env["OTEL_EXPORTER_OTLP_ENDPOINT"], "http://172.18.0.1:4317")
            self.assertEqual(env["SAKIOT_DATA_DIR"], web["workingDir"])
        spec = shadow.volume("test")["spec"]
        self.assertEqual(spec["persistentVolumeReclaimPolicy"], "Retain")
        self.assertEqual(spec["claimRef"], {"namespace": shadow.NS, "name": "media"})
        self.assertEqual(spec["local"]["path"], "/var/lib/sakiot-staging/data")

    def test_candidate_checks_repository_variant_and_commit(self):
        stage = {"revision": SHA, "schema_head": "00000000000000_first.sql",
                 "migrations": {"00000000000000_first.sql": "c" * 96}}
        data = {"format": 1, "environments": {}}
        for env in ("staging", "production"):
            data["environments"][env] = dict(stage, components={
                k: dict(repository=shadow.REGISTRY + k, variant=candidate.catalog.variant(k, env),
                        revision=SHA, digest="sha256:" + "1" * 64) for k in candidate.catalog.ALL})
        self.assertNotIn("bot", r.validate(candidate.select(data, SHA))["images"])
        with self.assertRaises(ValueError):
            candidate.select(data, "d" * 40)
        data["environments"]["staging"]["components"]["web"]["variant"] = "web-production"
        with self.assertRaises(ValueError):
            candidate.select(data, SHA)

    def test_foreign_namespace_cannot_be_parked(self):
        stack = shadow.Shadow()
        with patch.object(stack, "kube", return_value='{"metadata": {}}') as kube:
            with self.assertRaises(RuntimeError):
                stack.park()
            self.assertEqual(kube.call_count, 1)

    def test_failure_parks_without_advancing_verified(self):
        stack = shadow.Shadow()
        with (tempfile.TemporaryDirectory() as tmp, patch.object(shadow, "DEPLOY", Path(tmp)),
              patch.object(shadow, "STATE", Path(tmp)), patch.object(shadow, "capacity"),
              patch.object(shadow, "primary", return_value=(1, 2, {})), patch.object(shadow, "collector_address"),
              patch.object(shadow, "check_ledger"), patch.object(stack, "owned", return_value=False),
              patch.object(stack, "bootstrap") as bootstrap, patch.object(stack, "rollout", side_effect=RuntimeError),
              patch.object(stack, "park") as park):
            (Path(tmp) / "current.sha").write_text("d" * 40)
            with self.assertRaises(RuntimeError):
                stack.operate("deploy", RELEASE)
            bootstrap.assert_not_called()
            (Path(tmp) / "current.sha").write_text(SHA)
            with self.assertRaises(RuntimeError):
                stack.operate("deploy", RELEASE)
            park.assert_called_once()
            self.assertFalse((Path(tmp) / "verified").exists())

    def test_retention_uses_supersession_time(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            day = 86400
            for name, when in [("a", 0), ("b", 45), ("c", 46)]:
                src = root / name
                src.mkdir()
                (src / name).write_text(name)
                assets.publish(root, name, src, when * day, 30 * day)
                assets.publish(root, name, None, when * day, 30 * day)
            assets.publish(root, "c", None, 74 * day, 30 * day)
            self.assertTrue((root / "assets/a").exists())
            assets.publish(root, "c", None, 75 * day, 30 * day)
            self.assertFalse((root / "assets/a").exists())
            self.assertTrue((root / "assets/b").exists())
