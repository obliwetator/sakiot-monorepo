"""Offline production gates. Never contact a cluster or read real settings."""
from collections import Counter
import json
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import Mock, patch

import production as p
from production import admission as a, release, st

SHA = "a"*40
LEDGER = {"00000000000000": "a"*96}
CONFIG = {k: k+"-abc" for k in ("bot", "web", "migrate")}


def catalog():
    envs = {}
    for env in ("staging", "production"):
        components = {}
        for n, name in enumerate(st.manifest.COMPONENTS):
            variant = st.manifest.catalog.variant(name, env)
            digit = n + (4 if variant.endswith("-production") else 0)
            components[name] = dict(repository=st.manifest.REGISTRY+"/sakiot-"+name, variant=variant,
                                    revision="b"*40, digest="sha256:"+str(digit)*64)
        envs[env] = dict(revision=SHA, version="1.2.3", schema_head="00000000000000_base.sql",
                         migrations={"00000000000000_base.sql": "a"*96}, components=components)
    return dict(format=1, environments=envs)


def candidate():
    return release.select(catalog(), SHA, "123", "v1.2.3")


def stack():
    obj = p.Production()
    obj.uid, obj.gid, obj.collector = 1200, 1201, "172.18.255.254"
    return obj


class Admission(unittest.TestCase):
    def setUp(self):
        self.db: dict = dict(roles={"sakiot": -1, "sakiot_staging": -1},
                       databases={"sakiot_rouvas": -1, "sakiot_staging": -1}, clients=[], budget=77)
        self.counts: Counter = Counter()

    def check(self, *slots, **kwargs):
        return a.check(self.db, self.counts, slots, target=a.PROD, **kwargs)

    def test_pools_and_terminating_generations(self):
        self.assertEqual(self.check("preview-one"), 62)
        self.assertEqual(self.check(webs=2), 74)
        with self.assertRaisesRegex(a.Busy, "86"):
            self.check("preview-one", webs=2)
        self.counts[a.STAGE, "bot"] = 4
        self.assertEqual(self.check("preview-one"), 77)
        with self.assertRaisesRegex(a.Busy, "116"):
            self.check("preview-one", bots=4, webs=2)
        with self.assertRaises(a.Busy):
            self.check(bots=5)
        # A drain blocks a web surge at 100 connections. The 150 that the
        # installer requires fits four bots per environment and a preview.
        self.counts[a.STAGE, "bot"] = 1
        self.counts[a.PROD, "bot"] = 2
        with self.assertRaisesRegex(a.Busy, "79"):
            self.check(webs=2)
        self.db["budget"] = 127
        self.assertEqual(self.check(webs=2), 79)
        self.counts[a.STAGE, "bot"] = 4
        self.assertEqual(self.check("preview-one", bots=4, webs=2), 116)
        self.db["budget"] = 77
        self.counts[a.STAGE, "bot"] = self.counts[a.PROD, "bot"] = 1
        self.counts[a.PROD, "web"] = 2
        with self.assertRaises(a.Busy):
            a.check(self.db, self.counts, ["preview-one"], target="preview-one")

    def test_limits_real_clients_and_retry(self):
        self.db["roles"]["sakiot"] = 52
        with self.assertRaisesRegex(a.Busy, "roles"):
            self.check(webs=2)
        self.db["roles"]["sakiot"] = -1
        self.db["databases"]["sakiot_staging"] = 20
        with self.assertRaisesRegex(a.Busy, "databases"):
            self.check()
        self.db["databases"]["sakiot_staging"] = -1
        self.db["clients"] = [["sakiot", "sakiot_rouvas"]]*57
        with self.assertRaises(a.Busy):
            self.check()
        self.db["clients"] = [["ops", "postgres"]]*14
        with self.assertRaises(a.Busy):
            self.check(webs=2)
        self.db["clients"] = []
        with (patch.object(a, "snapshot", side_effect=[(self.counts, {"preview-one"}), (self.counts, set())]),
              patch.object(a.time, "sleep") as sleep):
            self.assertEqual(a.admit(None, lambda _: json.dumps(self.db), None, a.PROD, webs=2, wait=10), 74)
            sleep.assert_called_once()

    def test_interruption_inventory(self):
        def run(cmd, **kwargs):
            if cmd[0] == "systemctl":
                return "legacy.service" if cmd[-1] == p.BOTS else ""
            meta = dict(namespace=a.PROD, labels={"app": "bot"}, deletionTimestamp="now")
            pod = dict(metadata=meta, status=dict(phase="Running"))
            return json.dumps({"items": [pod, pod] if cmd[2] == "pods" else []})
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp)/"preview-partial").touch()
            counts, slots = a.snapshot(run, Path(tmp), a.STAGE)
            self.assertEqual(counts[a.PROD, "bot"], 3)
            self.assertEqual(slots, {"preview-partial"})


class Production(unittest.TestCase):
    def test_catalog_binding(self):
        staged = st.manifest.select(catalog(), SHA, "123")
        data = candidate()
        self.assertEqual(release.bind(data, staged), data)
        for bad in (dict(data, sha="d"*40), dict(data, build="100"), dict(data, templates="1"*64),
                    dict(data, images=staged["images"]), dict(data, version="1.2.4")):
            with self.assertRaises(ValueError):
                release.bind(bad, staged)
        for variant in ("web", "frontend", "migrate"):
            cat = catalog()
            comp = cat["environments"]["production"]["components"][variant]
            if variant == "web":
                comp["variant"] = "web-staging"
            else:
                comp["digest"] = "sha256:" + "f"*64
            with self.assertRaises(ValueError):
                release.select(cat, SHA, "123", "v1.2.3")
        with self.assertRaises(ValueError):
            release.select(catalog(), SHA, "123", "v1.2.4")

    def test_templates_isolated_and_independent(self):
        obj = stack()
        data = dict(candidate(), config=CONFIG)
        for name in ("frontend", "web", "bot"):
            dep = obj.deployment(name, data)
            self.assertEqual(dep, obj.deployment(name, dict(data, version="2.0.0", sha="c"*40)))
            pod = dep["spec"]["template"]["spec"]
            self.assertEqual(pod["priorityClassName"],
                             "system-node-critical" if name == "bot" else "sakiot-production")
            self.assertNotIn("staging", json.dumps(pod))
            self.assertFalse(pod["automountServiceAccountToken"])
            c = pod["containers"][0]
            if name != "frontend":
                self.assertEqual(c["resources"].get("limits"), dict(memory="1Gi") if name == "bot" else None)
                self.assertEqual(c["workingDir"], str(p.MEDIA))
                self.assertEqual(pod["securityContext"]["runAsUser"], 1200)
            if name == "web":
                self.assertEqual(c["readinessProbe"]["httpGet"]["port"], 8900)
                self.assertEqual(dep["spec"]["strategy"]["rollingUpdate"]["maxUnavailable"], 0)
                env = {e["name"]:e["value"] for e in c["env"]}
                self.assertEqual(env["DB_MAX_CONNECTIONS"], "20")
                self.assertEqual(env["SAKIOT_LOADTEST_ENABLED"], "false")
            if name == "bot":
                self.assertEqual(pod["terminationGracePeriodSeconds"], 86400)
        self.assertEqual(obj.storage("media", "node")["spec"]["local"]["path"], str(p.MEDIA))
        self.assertEqual(obj.storage("bundles", "node")["spec"]["claimRef"]["namespace"], a.PROD)

    def test_credentials(self):
        env = dict(DATABASE_URL="postgres://sakiot:fake@localhost/sakiot_rouvas",
                   PORT="8900", SAKIOT_DATA_DIR=str(p.MEDIA), CORS_ALLOWED_ORIGIN="https://"+p.HOST,
                   DISCORD_REDIRECT_URI="https://"+p.HOST+"/api/discord_login",
                   JWT_ACCESS_SECRET="a", JWT_REFRESH_SECRET="r", DISCORD_CLIENT_ID="id",
                   DISCORD_CLIENT_SECRET="secret", DISCORD_TOKEN="bot", APPLICATION_ID="id",
                   FBI_AGENT_REGISTRY_SECRET="rpc", SAKIOT_MEDIA_ARCHIVE_ENABLED="0",
                   BACKUP_DATABASE_URL="never-copy", DEV_LOGIN_SECRET="never-copy")
        cfg = p.settings(env)
        self.assertNotIn("never-copy", json.dumps(cfg))
        self.assertNotIn("DISCORD_TOKEN", cfg["web"])
        self.assertNotIn("JWT_REFRESH_SECRET", cfg["bot"])
        self.assertEqual(set(cfg["migrate"]), {"DATABASE_URL"})
        for bad in [dict(env, DATABASE_URL=env["DATABASE_URL"]+"_staging"), dict(env, PORT="8901"),
                    dict(env, DB_MAX_CONNECTIONS="50"), dict(env, DISCORD_TOKEN_RELEASE="other")]:
            with self.assertRaises(RuntimeError):
                p.settings(bad)

    def test_every_documented_setting_reaches_a_pod(self):
        text = (p.HERE.parents[1] / "production.env.example").read_text()
        lines = re.findall(r"^(# ?)?([A-Z][A-Z0-9_]*)=(.*)$", text, re.M)
        origin = "https://" + p.HOST
        env = {name: value for _, name, value in lines} | dict(
            CORS_ALLOWED_ORIGIN=origin, DISCORD_REDIRECT_URI=origin + "/api/discord_login")
        obj = stack()
        pods = [obj.deployment(name, dict(candidate(), config=CONFIG)) for name in ("web", "bot")]
        # A new name here is set in the example only. Add it to settings(), or to
        # HOST_ONLY if no pod needs it. The API docs stay off in production.
        self.assertEqual(st.undelivered(env, p.settings(env), pods), ["SAKIOT_API_DOCS"])
        self.assertNotIn("SAKIOT_API_DOCS", {name for off, name, _ in lines if not off})

    def test_backup_must_succeed_before_reviewed_append(self):
        obj = stack()
        obj.task = Mock()
        added = {"20261225000000": "b"*96}
        data = dict(candidate(), migrations={**LEDGER, **added})
        with (patch.object(p, "ledger", return_value=LEDGER),
              patch.object(p, "RUN", side_effect=RuntimeError("backup failed")) as run):
            with self.assertRaisesRegex(RuntimeError, "unreviewed"):
                obj.migrate(data, "test")
            run.assert_not_called()
            with (patch.object(Path, "read_text", return_value=json.dumps(added)),
                  self.assertRaisesRegex(RuntimeError, "backup failed")):
                obj.migrate(data, "test")
            obj.task.assert_not_called()
            self.assertEqual(run.call_args.args[0][-1], "pre-migrate")

    def test_interrupted_release_and_rollback(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name, value in dict(STATE=root, SITE=root/"site", ROUTE=root/"vhost", MARKER=root/"active").items():
            self.enterContext(patch.object(p, name, value))
        p.MARKER.touch()
        p.SITE.symlink_to(p.ROUTE)
        # Made by a renderer that has changed since.
        before = dict(candidate(), sha="b"*40, templates="f"*64)
        first = dict(release=before, config=CONFIG, staging="a"*64, previous=None,
                     deployments={name: {"saved": name} for name in st.APPS})
        p.promote(first)
        stack_mock = Mock()
        stack_mock.kube.return_value = '{"items":[]}'
        stack_mock.configs.return_value = CONFIG
        stack_mock.changed.return_value = False
        stack_mock.deployment.side_effect = lambda name, rel: {"name": name, "sha": rel["sha"]}
        stack_mock.rollout_primary.side_effect = RuntimeError("interrupted")
        stage = st.manifest.select(catalog(), SHA, "123")
        with (patch.object(p, "staged", return_value=("b"*64, stage)), patch.object(st, "units", return_value=[]),
              patch.object(st, "load_settings"), patch.object(p, "capacity"),
              patch.object(p, "ledger", return_value=LEDGER)):
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                p.operate(stack_mock, "deploy", candidate())
            self.assertEqual(p.read("verified"), st.digest(first))
            self.assertEqual(p.read("pending")["release"], candidate())
            stack_mock.rollout_primary.side_effect = None
            current = p.operate(stack_mock, "deploy", candidate())
            self.assertEqual(current["previous"], st.digest(first))
            self.assertIsNone(p.read("pending"))
            added = {"20261225000000": "b"*96}
            with patch.object(p, "ledger", return_value={**LEDGER, **added}):
                with self.assertRaisesRegex(RuntimeError, "schema"):
                    p.operate(stack_mock, "rollback", before["sha"])
                with patch.object(st, "reversible", return_value=True):
                    self.assertEqual(p.rollback_target(p.read("verified"), None, before["sha"]), first)
            restored = p.operate(stack_mock, "rollback", before["sha"])
            self.assertEqual(restored["release"], before)
            self.assertEqual(restored["deployments"], first["deployments"])
            self.assertEqual(stack_mock.rollout_primary.call_args.args[0]["deployments"], first["deployments"])
            self.assertFalse(stack_mock.rollout_primary.call_args.kwargs["migrate"])
            self.assertEqual(restored["previous"], st.digest(current))
            self.assertEqual(p.record(p.read("verified")), restored)

    def test_only_rollback_survives_missing_metrics(self):
        obj = stack()
        obj.bot_ready = Mock(return_value=True)
        obj.verify = obj.check_route = Mock()
        obj.changed = Mock(return_value=False)
        data = dict(candidate(), config=CONFIG)
        with (patch.object(p, "ledger", return_value=LEDGER),
              patch.object(st, "wait_for", side_effect=RuntimeError("metrics missing"))):
            with self.assertRaisesRegex(RuntimeError, "metrics"):
                obj.verify_all(data)
            obj.monitored = False
            obj.verify_all(data)
            obj.changed.return_value = True
            with self.assertRaisesRegex(RuntimeError, "template"):
                obj.verify_all(data)

    def test_fallback_keeps_lock_on_route_failure(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        active = root / "active"
        active.touch()
        info = dict(sha=SHA, migrations=LEDGER, frontend=SHA, unit="legacy")
        obj = Mock()
        obj.pods.return_value = []
        with (patch.object(p, "MARKER", active), patch.object(p, "read", return_value=info),
              patch.object(p, "legacy_info", return_value={"sha": SHA}),
              patch.object(p, "legacy_bot", return_value=True), patch.object(p, "legacy_web", return_value=True),
              patch.object(p, "ledger", return_value={}) as ledger, patch.object(p, "RUN") as run,
              patch.object(p, "capacity"), patch.object(p, "quiet") as quiet,
              patch.object(st, "switch_site"), patch.object(p.preview.WebStack, "check_route") as route):
            with self.assertRaisesRegex(RuntimeError, "schema"):
                p.fallback(obj)
            run.assert_not_called()
            ledger.return_value = LEDGER
            quiet.side_effect = RuntimeError("active call")
            with self.assertRaisesRegex(RuntimeError, "active call"):
                p.fallback(obj)
            run.assert_not_called()
            quiet.side_effect = None
            route.side_effect = RuntimeError("route failed")
            with self.assertRaisesRegex(RuntimeError, "route failed"):
                p.fallback(obj)
            self.assertTrue(active.exists())
            route.side_effect = None
            p.fallback(obj)
            self.assertFalse(active.exists())

    def test_handoff_checks_quiet_again_before_stopping_legacy(self):
        obj = stack()
        obj.task = obj.migrate = obj.apply_component = Mock()
        with (patch.object(p, "quiet", side_effect=[None, RuntimeError("new voice owner")]),
              patch.object(p, "capacity"), patch.object(p, "RUN") as run,
              patch.object(st, "switch_site") as switch, self.assertRaisesRegex(RuntimeError, "voice")):
            obj.rollout_primary(candidate(), "trial", True)
        switch.assert_not_called()
        run.assert_not_called()

    def test_unchanged_template_and_actual_surge(self):
        obj = stack()
        data = dict(candidate(), config=CONFIG)
        old = obj.deployment("web", data)
        old["metadata"]["annotations"] = {"kubectl.kubernetes.io/last-applied-configuration":json.dumps(old)}
        obj.app = Mock(return_value=json.dumps(old))
        obj.pods = Mock(return_value=[old["spec"]["template"]])
        obj.verify = Mock()
        with patch.object(p, "capacity") as guard:
            obj.apply_component("web", data)
            guard.assert_called_with(webs=1)
            obj.apply_component("web", dict(data, config=dict(CONFIG, web="changed")))
            guard.assert_called_with(webs=2)
            failed = obj.deployment("web", dict(data, config=dict(CONFIG, web="failed")))
            obj.pods.return_value.append(failed["spec"]["template"])
            obj.app.return_value = json.dumps(failed)
            self.assertEqual(obj.overlap("web", data), 2)
            obj.pods.return_value[0]["metadata"]["deletionTimestamp"] = "now"
            self.assertEqual(obj.overlap("web", data), 3)

    def test_cutover_requires_current_staging_and_legacy_sha(self):
        obj = Mock()
        obj.owned.return_value = False
        with (patch.object(p, "MARKER") as active, patch.object(p, "staged") as staged,
              patch.object(p, "legacy_info", return_value={"unit":"unit","sha":"d"*40}),
              patch.object(p, "quiet"), patch.object(p, "SITE") as site,
              patch.object(st, "units", side_effect=[[p.WEB], ["unit"]]), patch.object(st, "load_settings"),
              patch.object(p, "read", return_value=None)):
            active.exists.return_value = False
            staged.return_value = ("a"*64, st.manifest.select(catalog(), SHA, "123"))
            site.readlink.return_value = p.LEGACY
            with self.assertRaisesRegex(RuntimeError, "matching"):
                p.operate(obj, "cutover", candidate())
            active.touch.assert_not_called()
            obj.bootstrap.assert_not_called()

    def test_preflight_is_read_only_and_cutover_promotes_last(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        data = candidate()
        for name, value in dict(STATE=root, MARKER=root/"active").items():
            self.enterContext(patch.object(p, name, value))
        obj = Mock()
        obj.owned.return_value = False
        obj.configs.return_value = CONFIG
        obj.deployment.side_effect = lambda name, rel: {"name": name}
        stage = st.manifest.select(catalog(), SHA, "123")

        def rollout(live, attempt, first, migrate):
            self.assertTrue(migrate)
            self.assertTrue(first)
            self.assertTrue(p.MARKER.exists())
            self.assertEqual(live["config"], CONFIG)
            self.assertIsNone(p.read("verified"))
            self.assertEqual(p.read("pending")["release"], data)

        obj.rollout_primary.side_effect = rollout
        with (patch.object(p, "staged", return_value=("a"*64, stage)),
              patch.object(st, "load_settings"),
              patch.object(p, "initial", return_value={"sha": SHA}),
              patch.object(p, "capacity"), patch.object(st, "seed_assets") as seed):
            self.assertEqual(p.operate(obj, "preflight", data)["sha"], SHA)
            self.assertFalse(list(root.iterdir()))
            obj.bootstrap.assert_not_called()
            seed.assert_not_called()
            result = p.operate(obj, "cutover", data)
            obj.rollout_primary.assert_called_once()
            self.assertEqual(p.record(p.read("verified")), result)
            self.assertIsNone(p.read("pending"))
            with self.assertRaisesRegex(RuntimeError, "owner"):
                p.operate(obj, "cutover", data)

    def test_interrupted_other_environment_reserves_capacity(self):
        def run(cmd, **kwargs):
            if cmd[0] == "systemctl":
                return ""
            dep = dict(metadata=dict(namespace=a.PROD, name="web", generation=2),
                       spec=dict(strategy={"type":"RollingUpdate"}, replicas=1),
                       status=dict(observedGeneration=1, updatedReplicas=1, availableReplicas=1))
            pod = dict(metadata=dict(namespace=a.PROD, labels={"app":"web"}), status=dict(phase="Running"))
            return json.dumps({"items": [dep if cmd[2]=="deployments" else pod]})
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(a.Busy, "interrupted"):
                a.snapshot(run, Path(tmp), "preview-one")
            counts, _ = a.snapshot(run, Path(tmp), a.PROD)
            self.assertEqual(counts[a.PROD, "web"], 2)

    def test_broken_staging_never_blocks_production(self):
        def run(cmd, **kwargs):
            if cmd[0] == "systemctl":
                return ""
            items = []
            for app, status in (("bot", dict(observedGeneration=2, updatedReplicas=1, availableReplicas=0)),
                                ("web", dict(observedGeneration=1, updatedReplicas=1, availableReplicas=1))):
                meta = dict(namespace=a.STAGE, name=app, generation=2, labels={"app": app})
                if cmd[2] == "pods":
                    items.append(dict(metadata=meta, status=dict(phase="Running")))
                else:
                    items.append(dict(metadata=meta, status=status,
                                      spec=dict(strategy={"type": "RollingUpdate"}, replicas=1)))
            return json.dumps({"items": items})
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(a.Busy, "interrupted"):
                a.snapshot(run, Path(tmp), "preview-one")
            counts, _ = a.snapshot(run, Path(tmp), a.PROD)
            self.assertEqual((counts[a.STAGE, "bot"], counts[a.STAGE, "web"]), (1, 2))
