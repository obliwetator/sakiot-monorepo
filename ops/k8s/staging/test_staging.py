"""Offline staging gates. No external commands, cluster or credentials."""
import contextlib
import copy
import io
import json
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch, Mock

import staging as st
from staging import manifest

SHA = "a"*40
LEDGER = {"00000000000000": "c"*96}
RELEASE: dict = dict(sha=SHA, build="123", templates=manifest.templates(), version="1.2.3", migrations=LEDGER,
               images={name: "sha256:" + str(i)*64 for i, name in enumerate(manifest.COMPONENTS)},
               revisions={name: "b"*40 for name in manifest.COMPONENTS})
CONFIG = {key: key+"-1" for key in ("bot", "web", "migrate")}
ENV = dict(DATABASE_URL="postgres://sakiot_staging:pass@localhost/sakiot_staging",
           PORT="8901", SAKIOT_DATA_DIR=str(st.MEDIA), DB_MAX_CONNECTIONS="8",
           DISCORD_CLIENT_ID="123", DISCORD_CLIENT_SECRET="client", DEV_LOGIN_SECRET="dev",
           DEV_ACCOUNT_ID="9", JWT_ACCESS_SECRET="access", JWT_REFRESH_SECRET="refresh",
           CORS_ALLOWED_ORIGIN="https://" + st.HOST, OAUTH_ALLOWED_OPENER_ORIGINS="https://" + st.HOST,
           DISCORD_REDIRECT_URI="https://" + st.HOST + "/api/discord_login", SAKIOT_MEDIA_ARCHIVE_ENABLED="0",
           FBI_AGENT_REGISTRY_SECRET="registry", DISCORD_TOKEN="bot", APPLICATION_ID="123",
           BACKUP_DATABASE_URL="not-for-pods")


def example(environment):
    """Every setting of the real example, and the names of the required ones."""
    text = (st.HERE.parents[1] / (environment + ".env.example")).read_text()
    lines = re.findall(r"^(# ?)?([A-Z][A-Z0-9_]*)=(.*)$", text, re.M)
    origin = "https://" + st.HOST
    return {name: value for _, name, value in lines} | dict(
        DB_MAX_CONNECTIONS="8", CORS_ALLOWED_ORIGIN=origin, DISCORD_REDIRECT_URI=origin + "/api/discord_login",
    ), {name for off, name, _ in lines if not off}


def stack():
    result = st.Staging()
    result.uid, result.gid, result.collector, result.config_revision = 123, 222, "172.18.0.3", ""
    return result


class Contracts(unittest.TestCase):
    def test_verified_variants_only(self):
        catalog: dict = dict(format=1, environments={})
        for env in ("staging", "production"):
            stage: dict = dict(revision=SHA, version="1.2.3", schema_head="00000000000000_base.sql",
                         migrations={"00000000000000_base.sql": "c"*96}, components={})
            for name in manifest.COMPONENTS:
                stage["components"][name] = dict(repository=manifest.REGISTRY+"/sakiot-"+name,
                    variant=manifest.catalog.variant(name, env), revision="b"*40, digest=RELEASE["images"][name])
            catalog["environments"][env] = stage
        self.assertEqual(manifest.select(catalog, SHA, "123"),
                         dict(RELEASE, production=manifest.promotion_id(RELEASE)))
        with self.assertRaises(ValueError):
            manifest.select(catalog, "d"*40, "123")
        catalog["environments"]["staging"]["components"]["bot"]["variant"] = "bot-production"
        with self.assertRaises(ValueError):
            manifest.select(catalog, SHA, "123")
        for bad in (dict(RELEASE, templates="stale"), dict(RELEASE, extra=True),
                    dict(RELEASE, images=dict(RELEASE["images"], bot="latest"))):
            with self.assertRaises(ValueError):
                manifest.validate(bad)

    def test_settings_and_configuration_roll_only_consumers(self):
        env = st.split_settings(ENV)
        self.assertEqual(set(env["migrate"]), {"DATABASE_URL"})
        self.assertNotIn("not-for-pods", json.dumps(env))
        self.assertNotIn("DISCORD_TOKEN", env["web"])
        self.assertNotIn("DISCORD_TOKEN_RELEASE", env["web"])
        self.assertEqual(env["bot"]["DISCORD_TOKEN"], "bot")
        self.assertEqual(env["bot"]["DISCORD_TOKEN_RELEASE"], "bot")
        self.assertEqual(env["bot"]["APPLICATION_ID_RELEASE"], "123")
        self.assertNotIn("JWT_ACCESS_SECRET", env["bot"])
        optional = dict(ENV)
        optional.pop("OAUTH_ALLOWED_OPENER_ORIGINS")
        self.assertNotIn("OAUTH_ALLOWED_OPENER_ORIGINS", st.split_settings(optional)["web"])
        with self.assertRaises(RuntimeError):
            st.split_settings(dict(ENV, DATABASE_URL=ENV["DATABASE_URL"].replace("staging", "prod")))
        with tempfile.TemporaryDirectory() as tmp, patch.object(st, "STATE", Path(tmp)):
            (st.STATE / "config-key").write_bytes(b"a"*32)
            obj = stack()
            obj.kube = Mock()
            cfg = obj.configs(env)
            changed = obj.configs(st.split_settings(dict(ENV, JWT_ACCESS_SECRET="new")))
            self.assertEqual([k for k in cfg if cfg[k] != changed[k]], ["web"])
            self.assertTrue(all(c.kwargs["obj"]["immutable"] for c in obj.kube.call_args_list))

    def test_every_documented_setting_reaches_a_pod(self):
        env, required = example("staging")
        self.assertTrue(required)
        pods = [stack().deployment(name, dict(RELEASE, config=CONFIG)) for name in ("web", "bot")]
        # A failure here means a new setting is named in the example only. Add
        # it to split_settings(), or to HOST_ONLY if no pod needs it.
        self.assertEqual(st.undelivered(env, st.split_settings(env), pods), [])

    def test_unset_settings_stop_a_deploy_and_unused_ones_are_reported(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(st, "SETTINGS", Path(tmp)):
            env, required = example("staging")
            path = Path(tmp) / "staging.env"

            def write(**changes):
                values = dict.fromkeys(required, "hidden-value") | changes
                path.write_text("# comment\n" + "".join(f"{k}={v}\n" for k, v in values.items()))

            def load():
                build, err = Mock(return_value=st.split_settings(env)), io.StringIO()
                with contextlib.redirect_stderr(err):
                    st.load_settings(stack(), build)
                return build, err.getvalue()

            for blank in ("", '""', "''"):
                write(JWT_ACCESS_SECRET=blank)
                with self.assertRaisesRegex(RuntimeError, "set JWT_ACCESS_SECRET in /etc/sakiot/staging.env"):
                    load()
            write()
            build, message = load()
            build.assert_called_once()
            self.assertEqual(message, "")
            write(SAKIOT_NEW_LIMIT="hidden-value")
            _, message = load()
            self.assertIn("::warning::staging.env sets SAKIOT_NEW_LIMIT, which no pod gets", message)
            self.assertNotIn("hidden-value", message)

            _, production = example("production")
            (Path(tmp) / "production.env").write_text("".join(f"{k}=x\n" for k in production - {"DISCORD_TOKEN"}))
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                st.warn_next_release()
            self.assertIn("production.env lacks DISCORD_TOKEN.", err.getvalue())

    def test_no_restarts_on_metadata_changes(self):
        obj = stack()
        rel = dict(RELEASE, config=CONFIG)
        for name in ("bot", "web", "frontend"):
            before = obj.deployment(name, rel)
            after = obj.deployment(name, dict(rel, sha="c"*40, version="2.0.0"))
            self.assertEqual(before, after)
            pod = before["spec"]["template"]["spec"]
            self.assertFalse(pod["automountServiceAccountToken"])
            self.assertNotIn("hostPath", json.dumps(pod))
            self.assertNotIn("sakiot-preview", json.dumps(pod))
            if name != "frontend":
                self.assertNotIn("fsGroup", pod["securityContext"])
                self.assertEqual(pod["securityContext"]["runAsUser"], 123)
        bot = obj.deployment("bot", rel)["spec"]
        self.assertEqual(bot["strategy"]["rollingUpdate"], dict(maxUnavailable=0, maxSurge=1))
        self.assertEqual(bot["minReadySeconds"], 10)
        self.assertEqual(bot["progressDeadlineSeconds"], 600)
        self.assertEqual(bot["template"]["spec"]["terminationGracePeriodSeconds"], 86400)
        c = bot["template"]["spec"]["containers"][0]
        self.assertEqual(c["readinessProbe"]["grpc"]["port"], 50051)
        self.assertNotIn("livenessProbe", c)
        self.assertNotIn("cpu", c["resources"]["limits"])
        env = {e["name"]: e.get("value") for e in c["env"]}
        self.assertEqual(env["BOT_RUNTIME"], "k3s")
        self.assertEqual(env["DRAIN_TIMEOUT_SECONDS"], "84600")
        self.assertEqual({k for k in env if env[k] is None}, {"POD_NAME", "POD_UID", "POD_IP"})
        self.assertEqual(obj.deployment("web", rel)["spec"]["strategy"]["type"], "Recreate")
        job = obj.job("migrate", rel, "abc")["spec"]["template"]["spec"]
        self.assertNotIn("initContainers", job)
        self.assertNotIn("seed", json.dumps(job))
        self.assertEqual(job["containers"][0]["image"], obj.image(rel, "migrate"))

    def test_capacity_and_migrations(self):
        self.assertEqual(st.budget(4), (77, 36))
        self.assertEqual(st.budget(1, True), (74, 33))
        with self.assertRaises(RuntimeError):
            st.budget(5)
        extra = dict(LEDGER, **{"20260101000000": "d"*96})
        self.assertTrue(st.migration_needed(LEDGER, extra))
        self.assertFalse(st.migration_needed(extra, extra))
        for old in (extra, {}, {"00000000000000": "x"*96}):
            with self.assertRaises(RuntimeError):
                st.migration_needed(old, LEDGER)
        with patch.object(st, "query", return_value="f"), self.assertRaises(RuntimeError):
            st.quiet()

    def test_drainer_or_stale_database_never_satisfies_gate(self):
        obj = stack()
        rel = dict(RELEASE, config=CONFIG)
        dep = obj.deployment("bot", rel)
        dep["metadata"]["generation"] = 2
        dep["status"] = dict(observedGeneration=2, updatedReplicas=1, availableReplicas=1, replicas=1)
        obj.app = Mock(return_value=json.dumps(dep))
        pod = copy.deepcopy(dep["spec"]["template"])
        pod["metadata"].update(name="bot-new", uid="a"*36)
        pod["status"] = dict(podIP="10.42.0.1", containerStatuses=[dict(ready=True, imageID=rel["images"]["bot"])])
        old = copy.deepcopy(pod)
        old["metadata"]["deletionTimestamp"] = "now"
        obj.pods = Mock(return_value=[old])
        with patch.object(st, "query", return_value="f") as db:
            self.assertFalse(obj.bot_ready(rel))
            db.assert_not_called()
            obj.pods.return_value.append(pod)
            self.assertFalse(obj.bot_ready(rel))
            self.assertIn("10.42.0.1:50051", db.call_args.args[0])
            db.return_value = "t"
            self.assertTrue(obj.bot_ready(rel))

    def test_cutover_order_and_quiet_recheck(self):
        obj = stack()
        events = []
        obj.apply_component = lambda name, rel: events.append(name+("-standby" if obj.standby else ""))
        obj.task = lambda name, *_: events.append(name)
        obj.migrate = lambda *_: events.append("ledger")
        obj.verify_all = lambda *_: events.append("verified")
        obj.bot_ready = Mock(return_value=True)
        with (patch.object(st, "RUN", side_effect=lambda args: events.append(args[-1])),
              patch.object(st, "quiet", side_effect=lambda: events.append("quiet")),
              patch.object(st, "admit"), patch.object(st, "legacy_unit", return_value="old-bot"),
              patch.object(st, "switch", side_effect=lambda _: events.append("route")),
              patch.object(st.preview.WebStack, "check_route")):
            obj.rollout_primary(RELEASE, "abc", True)
        self.assertEqual(events, ["stage", "ledger", "frontend", "bot", "quiet", "old-bot", "quiet",
                                  "web-standby", "quiet", "route", st.WEB, "web", "verified", "commit"])

    def test_failed_deploy_leaves_only_pending_and_rollback_restores_verified(self):
        with (tempfile.TemporaryDirectory() as tmp, patch.object(st, "STATE", Path(tmp)),
              patch.object(st, "MARKER", Path(tmp)/"active"), patch.object(st, "SITE", Path(tmp)/"site"),
              patch.object(st, "admit"), patch.object(st, "load_settings"), patch.object(st, "warn_next_release"),
              patch.object(st, "units", return_value=[]), patch.object(st, "ledger", return_value=LEDGER)):
            st.SITE.symlink_to(st.ROUTE)
            st.MARKER.touch()
            obj = Mock()
            obj.pods.return_value = []
            obj.kube.return_value = '{"items":[]}'
            obj.configs.return_value = CONFIG
            obj.deployment.side_effect = lambda name, rel: {"name": name, "sha": rel["sha"]}
            original = st.render_record(RELEASE, CONFIG, None, {"bot": "as first applied"})
            st.preview.save(st.STATE/"pending", original)
            key = st.promote(original)
            obj.rollout_primary.side_effect = RuntimeError("rollout failed")
            new = dict(RELEASE, sha="d"*40)
            with self.assertRaises(RuntimeError):
                st.operate(obj, "deploy", new)
            self.assertEqual(st.read("verified"), key)
            self.assertEqual(st.read("pending")["release"], new)
            with self.assertRaises(RuntimeError):
                st.operate(obj, "deploy", dict(new, sha="e"*40))
            obj.rollout_primary.side_effect = None
            self.assertEqual(st.operate(obj, "rollback"), original)
            self.assertFalse(obj.rollout_primary.call_args.kwargs["migrate"])
            self.assertEqual(obj.rollout_primary.call_args.args[0]["deployments"], original["deployments"])
            self.assertIsNone(st.read("pending"))
            self.assertEqual(st.read("verified"), key)

    def test_renderer_upgrade_replays_only_the_deployments_it_saved(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(st, "STATE", Path(tmp)):
            old = dict(RELEASE, templates="f"*64)
            saved = {name: {"saved": name} for name in st.APPS}
            record = st.render_record(old, CONFIG, None, saved)
            st.preview.save(st.STATE / "pending", record)
            key = st.promote(record)
            self.assertEqual(st.receipt(key), record)
            self.assertEqual(st.restorable(st.receipt(key), LEDGER), record)
            obj = stack()
            self.assertEqual(obj.desired("bot", st.live(record)), {"saved": "bot"})
            # A record from before deployments were saved needs its renderer.
            bare = {k: v for k, v in record.items() if k != "deployments"}
            with self.assertRaises(ValueError):
                st.restorable(bare, LEDGER)
            self.assertEqual(st.restorable(dict(bare, release=RELEASE), LEDGER)["release"], RELEASE)
            current = st.live(dict(bare, release=RELEASE))
            self.assertEqual(obj.desired("bot", current), obj.deployment("bot", current))
            st.preview.save(st.STATE / key, dict(record, config={}))
            with self.assertRaises(RuntimeError):
                st.receipt(key)

    def test_rollback_crosses_only_reviewed_migrations(self):
        added = {"20260101000000": "d"*96}
        ahead = dict(LEDGER, **added)
        self.assertTrue(st.reversible(LEDGER, LEDGER))
        self.assertFalse(st.reversible(ahead, LEDGER))
        with patch.object(Path, "read_text", return_value=json.dumps(added)):
            self.assertTrue(st.reversible(ahead, LEDGER))
            self.assertFalse(st.reversible(LEDGER, ahead))
            self.assertFalse(st.reversible(ahead, {}))
            self.assertFalse(st.reversible(ahead, {"00000000000000": "x"*96}))
            self.assertFalse(st.reversible(dict(LEDGER, **{"20260101000000": "e"*96}), LEDGER))
            self.assertFalse(st.reversible(dict(ahead, **{"20260102000000": "d"*96}), LEDGER))

    def test_settings_are_allowlisted(self):
        archive = {name: "s3" for name in st.ARCHIVE}
        secret = dict(ENV, SAKIOT_MEDIA_S3_ACCESS_KEY_ID="hidden", BACKUP_DATABASE_URL="hidden")
        self.assertNotIn("hidden", json.dumps(st.split_settings(secret)))
        self.assertEqual(st.web_settings(ENV)["DATABASE_URL"],
                         "postgres://sakiot_staging:pass@172.18.0.1/sakiot_staging")
        with self.assertRaisesRegex(RuntimeError, "missing staging web settings"):
            st.web_settings(dict(ENV, SAKIOT_MEDIA_ARCHIVE_ENABLED="1"))
        enabled = st.split_settings(dict(ENV, **archive, SAKIOT_MEDIA_ARCHIVE_ENABLED="on"))
        for name in ("web", "bot"):
            self.assertLessEqual(archive.items(), enabled[name].items())
        for key, value in [("DB_MAX_CONNECTIONS", "20"), ("PORT", "8900"), ("SAKIOT_DATA_DIR", "/data"),
                           ("DATABASE_URL", ENV["DATABASE_URL"] + "?host=other"),
                           ("DATABASE_URL", ENV["DATABASE_URL"].replace("staging", "production"))]:
            with self.assertRaisesRegex(RuntimeError, "unexpected staging"):
                st.web_settings(dict(ENV, **{key: value}))

    def test_volumes_keep_their_data_and_assets_outlive_a_release(self):
        for name, path in (("media", "/var/lib/sakiot-staging/data"), ("bundles", str(st.BUNDLES))):
            spec = st.volume(name, "node")["spec"]
            self.assertEqual(spec["persistentVolumeReclaimPolicy"], "Retain")
            self.assertEqual(spec["claimRef"], {"namespace": st.NS, "name": name})
            self.assertEqual(spec["local"]["path"], path)
        obj = stack()
        rel = dict(RELEASE, config=CONFIG)
        for action in ("stage", "commit"):
            pod = obj.job(action, rel, "attempt")["spec"]["template"]["spec"]
            self.assertEqual(pod["containers"][0]["command"][-1], "30")
            self.assertNotIn("secretRef", json.dumps(pod))
            self.assertNotIn("sakiot-preview", json.dumps(pod))
        for action in ("seed", "remove"):
            with self.assertRaises(ValueError):
                obj.job(action, rel, "attempt")

    def test_collector_requires_private_publish_and_narrow_egress(self):
        binding = '[{"HostIp":"172.18.0.1","HostPort":"4317"}]'
        with patch.object(st.preview, "run", return_value=binding + " 172.18.0.3") as inspect:
            self.assertEqual(st.collector_address(), "172.18.0.3")
            for bad in ("null 172.18.0.3", binding.replace("172.18.0.1", "127.0.0.1") + " 172.18.0.3",
                        binding + " 10.0.0.5"):
                inspect.return_value = bad
                with self.assertRaises(RuntimeError):
                    st.collector_address()
        spec = stack().collector_policy()["spec"]
        self.assertEqual(spec["podSelector"]["matchExpressions"],
                         [{"key": "app", "operator": "In", "values": ["web", "bot"]}])
        self.assertEqual(spec["egress"], [{
            "to": [{"ipBlock": {"cidr": "172.18.0.1/32"}}, {"ipBlock": {"cidr": "172.18.0.3/32"}}],
            "ports": [{"protocol": "TCP", "port": 4317}],
        }])

    def test_missing_collector_blocks_everything_but_rollback(self):
        with patch.object(st.preview, "run", return_value="null "):
            for action in ("deploy", "cutover", "verify"):
                with self.assertRaises(ValueError):
                    st.collector(action)
            self.assertIsNone(st.collector("rollback"))

    def test_backup_precedes_append_and_failure_stops_job(self):
        obj = stack()
        obj.task = Mock()
        old = LEDGER
        new = dict(old, **{"20260101000000": "d"*96})
        with (patch.object(st, "configuration", return_value={}),
              patch.object(st, "RUN", side_effect=RuntimeError("failed")) as run,
              patch.object(st, "ledger", return_value=old), self.assertRaises(RuntimeError)):
            obj.migrate(dict(RELEASE, migrations=new), "test")
        self.assertEqual(run.call_args.args[0][-1], "pre-migrate")
        obj.task.assert_not_called()
        with (patch.object(st, "configuration", return_value={"SAKIOT_SKIP_DB_BACKUP": "1"}),
              patch.object(st, "ledger", side_effect=[old, old]), self.assertRaises(RuntimeError)):
            obj.migrate(dict(RELEASE, migrations=new), "test")
        obj.task.assert_called_once()

    def test_fallback_requires_compatible_release_and_verified_route_before_unlock(self):
        with (tempfile.TemporaryDirectory() as tmp, patch.object(st, "STATE", Path(tmp)),
              patch.object(st, "DEPLOY", Path(tmp)), patch.object(st, "MARKER", Path(tmp)/"active"),
              patch.object(st, "LEGACY", Path(tmp)/"vhost"), patch.object(st, "admit"),
              patch.object(st, "ledger") as ledger, patch.object(st, "RUN") as run,
              patch.object(st, "query", return_value="t"), patch.object(st, "switch") as switch,
              patch.object(st, "legacy_web_ready", return_value=True),
              patch.object(st.preview.WebStack, "check_route") as edge):
            obj = stack()
            obj.owned = Mock(return_value=True)
            obj.pods = Mock(return_value=[])
            obj.kube = Mock(return_value='{"items":[]}')
            st.MARKER.touch()
            st.LEGACY.write_text("legacy vhost")
            unit = "sakiot-staging-fbi-agent@staging-abc.service"
            (st.DEPLOY/"current-bot.unit").write_text(unit)
            (st.DEPLOY/"current.sha").write_text(SHA)
            (st.DEPLOY/"current-bot.grpc").write_text("127.0.0.1:1234")
            info = dict(migrations=LEDGER, unit=unit, sha=SHA, frontend=SHA, grpc="127.0.0.1:1234",
                        nginx=st.hashlib.sha256(st.LEGACY.read_bytes()).hexdigest())
            st.preview.save(st.STATE/"legacy", info)
            ledger.return_value = {}
            with self.assertRaises(RuntimeError):
                st.operate(obj, "fallback")
            run.assert_not_called()
            ledger.return_value = LEDGER
            edge.side_effect = RuntimeError("broken route")
            with self.assertRaises(RuntimeError):
                st.operate(obj, "fallback")
            self.assertTrue(st.MARKER.exists())
            edge.side_effect = None
            st.operate(obj, "fallback")
            self.assertFalse(st.MARKER.exists())
            switch.assert_called_with(st.LEGACY)
            self.assertIn("bot", obj.kube.call_args.args)
