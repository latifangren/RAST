#!/usr/bin/env python3
"""Offline unit tests for scripts/deploy-live-harness.py (zero live mutations)."""
import json
import pathlib
import runpy
import os
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
from unittest import mock

harness = runpy.run_path(str(pathlib.Path(__file__).with_name('deploy-live-harness.py')))

SANDBOX_STRICT = {
    'ProtectSystem': 'strict',
    'ProtectHome': 'yes',
    'PrivateTmp': 'yes',
    'PrivateDevices': 'yes',
}


def make_line(
    mount_id,
    parent_id,
    maj_min,
    root,
    mount_point,
    opts,
    optional,
    fs_type,
    source,
    super_opts,
):
    opt_part = (' ' + ' '.join(optional)) if optional else ''
    return (
        f'{mount_id} {parent_id} {maj_min} {root} {mount_point} {opts}{opt_part} '
        f'- {fs_type} {source} {super_opts}'
    )


class Phase6DeploymentTests(unittest.TestCase):
    def test_schema_42_redeploy_and_phase6_profile_preflight(self):
        schema_42 = {'version': 42, 'app_shortcuts': True, 'quick_check': 'ok'}
        schema_41 = {'version': 41, 'app_shortcuts': False, 'quick_check': 'ok'}
        self.assertTrue(harness['validate_deploy_profile_schema'](schema_42, phase6=True))
        self.assertFalse(harness['validate_deploy_profile_schema'](schema_41, phase6=True))
        migrations_42 = [{'version': 41, 'success': 1}, {'version': 42, 'success': 1}]
        self.assertEqual(harness['expected_deploy_migrations'](migrations_42), migrations_42)
        self.assertEqual(
            harness['expected_deploy_migrations']([{'version': 41, 'success': 1}]),
            migrations_42,
        )

    def test_phase6_dropin_restore_and_systemd_format(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            evidence = root / 'evidence'
            evidence.mkdir()
            web = root / 'rast.service.d' / 'phase6-backup.conf'
            helper = root / 'rast-storage-helper.service.d' / 'phase6-backup.conf'
            web.parent.mkdir()
            helper.parent.mkdir()
            web.write_text('[Service]\nEnvironment=ORIGINAL=1\n')
            web.chmod(0o640)
            config = root / 'rast.toml'
            config.write_text('original config\n')
            config.chmod(0o600)
            config_meta = harness['_stat_metadata'](config)
            shutil = harness['shutil']
            shutil.copy2(config, evidence / 'rast.toml')

            harness_globals = harness['apply_phase6_dropins'].__globals__
            with mock.patch.dict(harness_globals, {
                'PHASE6_DROPIN_PATHS': {'rast.service': web, 'rast-storage-helper.service': helper},
                'PHASE6_BACKUP_DIR': root / 'backups' / 'rast',
                'PHASE6_RECOVERY_EVIDENCE_DIR': root / 'backups' / 'phase6-recovery',
                'CONFIG_PATH': config,
            }), mock.patch.object(harness_globals['os'], 'chown'):
                dropins = harness['capture_phase6_dropins'](evidence)
                phase6 = {'config_metadata': config_meta, 'dropins': dropins}
                harness['apply_phase6_dropins']()
                text = web.read_text()
                lines = text.splitlines()
                self.assertEqual(lines[0], '[Service]')
                self.assertNotIn('\\n', text)
                self.assertIn(f"Environment=RAST_BACKUP_DIR={root / 'backups' / 'rast'}", lines)
                excludes_line = next(l for l in lines if l.startswith('Environment=RAST_BACKUP_DATA_EXCLUDES='))
                excludes = excludes_line.split('=', 2)[2].split(',')
                self.assertEqual(len(excludes), 8)
                self.assertTrue(all(item.startswith('AppData/') for item in excludes))
                self.assertIn(f"ReadWritePaths={root / 'backups' / 'rast'}", lines)

                helper_text = helper.read_text()
                helper_lines = helper_text.splitlines()
                self.assertNotIn('\\n', helper_text)
                self.assertIn(
                    f"Environment=RAST_RECOVERY_EVIDENCE_DIR={root / 'backups' / 'phase6-recovery'}",
                    helper_lines,
                )
                self.assertEqual(helper_lines[-1], f"ReadWritePaths={root / 'backups' / 'rast'}")

                config.write_text('modified config\n')
                web.write_text('modified web drop-in\n')
                helper.write_text('new helper drop-in\n')
                harness['restore_phase6_configuration'](evidence, {'phase6': phase6})

            self.assertEqual(config.read_text(), 'original config\n')
            self.assertEqual(web.read_text(), '[Service]\nEnvironment=ORIGINAL=1\n')
            self.assertFalse(helper.exists())
            self.assertEqual(web.stat().st_mode & 0o777, 0o640)

    def test_compare_snapshots_supports_schema42_phase6_redeploy_and_preserves_shortcuts(self):
        backup_path = str(harness['PHASE6_BACKUP_DIR'])
        root_mount = make_line(1, 0, '8:1', '/', '/', 'rw,relatime', [], 'ext4', '/dev/root', 'rw')
        disk_mount = make_line(2, 1, '8:17', '/', '/mnt/hdd2_HDD-1', 'rw,relatime', [], 'ext4', '/dev/sdb1', 'rw')
        backup_mount = make_line(
            3, 2, '8:17', '/backups/rast', backup_path, 'rw,nosuid,nodev', [],
            'ext4', '/dev/sdb1', 'rw',
        )
        shortcuts = [{'id': 'a', 'url': 'http://192.168.100.40:5244/'}, {'id': 'b', 'url': 'http://192.168.100.40:3000/'}]
        service_ok = {'ActiveState': 'active', 'NRestarts': '0', 'UnitFileState': 'enabled', 'MainPID': '1234'}
        before = {
            'containers': [{'id': 'c1'}],
            'identities': {'rast': 'uid=996(rast) gid=996(rast)'},
            'mountinfo': {'host': root_mount + '\n' + disk_mount, 'web': root_mount + '\n' + disk_mount},
            'services': {u: dict(service_ok) for u in harness['MONITORED_UNITS']},
            'casaos_journal': {'fatal_count': 0},
            'established_8720': 0,
            'directory_metadata': {'/DATA': {'uid': 0, 'gid': 0}},
            'unit_sandbox': dict(SANDBOX_STRICT, ReadWritePathsList=['/var/lib/rast', '/srv/rast']),
            'migrations': [{'version': 41, 'success': 1}, {'version': 42, 'success': 1}],
            'tables': {'app_shortcuts': shortcuts},
            'hashes': {str(harness['LIVE_BIN']): 'oldsha', str(harness['CONFIG_PATH']): 'cfgsha'},
        }
        after = json.loads(json.dumps(before))
        after['mountinfo']['web'] = root_mount + '\n' + disk_mount + '\n' + backup_mount
        after['unit_sandbox']['ReadWritePathsList'].append(backup_path)
        after['hashes'][str(harness['LIVE_BIN'])] = 'newsha'

        with mock.patch.dict(
            harness['compare_snapshots'].__globals__,
            {'file_sha256': lambda path: 'newsha'},
        ):
            comp = harness['compare_snapshots'](
                before,
                after,
                mode='deploy',
                expected_candidate_sha='newsha',
                expected_shortcuts=2,
                preserve_shortcuts=True,
                allow_phase6_backup_mount=True,
            )
            strict = harness['compare_snapshots'](
                before, after, mode='deploy', expected_candidate_sha='newsha',
                expected_shortcuts=2, preserve_shortcuts=True,
            )
            self.assertFalse(strict['checks']['web_mountinfo_normalized_equal'])
        self.assertTrue(comp['passed'], comp['checks'])
        self.assertTrue(comp['checks']['app_shortcuts_preserved'])
        self.assertTrue(comp['checks']['hashes_except_live_rast_equal'])

    def test_readiness_failure_records_before_mocked_rollback(self):
        events = []

        class Recorder:
            def save_json(self, name, payload):
                events.append(('save', name, payload))

            def write_failure(self, stage, failed_subcheck, exc):
                events.append(('failure', stage, failed_subcheck))

        def http_json(method, path, expected=200):
            events.append(('request', method, path, expected))
            return ({
                'ready': False,
                'gates': [
                    {'id': 'backup-verified', 'satisfied': True, 'detail': 'private diagnostic'},
                    {'id': 'rollback-available', 'satisfied': False, 'detail': 'private diagnostic'},
                ],
            }, 200)

        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(harness['HarnessError']):
                try:
                    harness['run_removal_readiness_check'](http_json, Recorder())
                except BaseException as exc:
                    harness['handle_verification_failure'](
                        tmp, 'binary-backup', 'removal-readiness', 'phase6_removal_readiness', exc,
                        Recorder(), rollback_fn=lambda *args: events.append(('rollback', args[2])),
                    )
                    raise

        self.assertEqual(events[0], ('request', 'GET', '/api/admin/storage/casaos/removal-readiness', 200))
        self.assertEqual(events[-1], ('rollback', 'verification gate failed at removal-readiness/phase6_removal_readiness'))
        saved = next(item[2] for item in events if item[0] == 'save')
        self.assertNotIn('detail', saved['gates'][0])

    def test_removal_readiness_http_timeout_is_long_enough(self):
        self.assertGreaterEqual(
            harness['http_timeout_for_path']('/api/admin/storage/casaos/removal-readiness'), 180
        )
        self.assertEqual(harness['http_timeout_for_path']('/api/auth/login'), 30)


class ReadinessAndRecorderTests(unittest.TestCase):
    def test_wait_until_retries_transient_errors_then_passes(self):
        clock_val = {'t': 10.0}
        sleeps = []
        calls = {'n': 0}

        def probe():
            calls['n'] += 1
            if calls['n'] < 3:
                return False, {'attempt': calls['n']}, 'exit 3'
            if calls['n'] == 3:
                raise ConnectionRefusedError('socket not ready yet')
            return True, {'ok': True}, None

        res = harness['wait_until'](
            probe,
            timeout_s=5.0,
            interval_s=0.1,
            label='helper',
            clock=lambda: clock_state_bump(clock_val),
            sleep=lambda dt: (sleeps.append(dt), clock_val.__setitem__('t', clock_val['t'] + dt)),
        )
        self.assertEqual(res['attempts'], 4)
        self.assertEqual(res['detail'], {'ok': True})
        self.assertEqual(len(sleeps), 3)
        self.assertIn('exit 3', res['transient_errors'])
        self.assertTrue(any('ConnectionRefusedError' in e for e in res['transient_errors']))

    def test_wait_until_timeout_raises_diagnostic_error(self):
        clock_val = {'t': 0.0}

        def probe():
            return False, {'exit': 3}, 'storage helper off'

        with self.assertRaises(harness['ReadinessTimeoutError']) as ctx:
            harness['wait_until'](
                probe,
                timeout_s=0.3,
                interval_s=0.1,
                label='storage helper status as root',
                clock=lambda: clock_val['t'],
                sleep=lambda dt: clock_val.__setitem__('t', clock_val['t'] + dt),
            )
        msg = str(ctx.exception)
        self.assertIn('storage helper status as root', msg)
        self.assertIn('storage helper off', msg)

    def test_split_worker_and_helper_restarts_record_subchecks_and_redact_traceback(self):
        with tempfile.TemporaryDirectory() as tmp:
            rec = harness['SubcheckRecorder'](tmp, secrets=['SECRET_TOKEN_XYZ'])
            clock_val = {'t': 0.0}
            w_calls = {'n': 0}
            h_calls = {'root': 0, 'rast': 0}

            def fake_cmd(*args, check=True, **kwargs):
                if args[:2] == ('systemctl', 'show') and 'MainPID' in args:
                    unit = args[2]
                    if unit == 'rast-worker.service':
                        return subprocess.CompletedProcess(args, 0, '201\n' if w_calls['n'] else '101\n', '')
                    return subprocess.CompletedProcess(args, 0, '202\n' if h_calls['root'] else '102\n', '')
                if args[:2] == ('systemctl', 'is-active'):
                    return subprocess.CompletedProcess(args, 0, 'active\n', '')
                if args[:2] == ('systemctl', 'restart'):
                    if args[2] == 'rast-worker.service':
                        w_calls['n'] += 1
                    else:
                        h_calls['root'] += 1
                    return subprocess.CompletedProcess(args, 0, '', '')
                raise AssertionError(args)

            w_res = harness['restart_and_verify_worker'](
                rec,
                expected_sha256='deadbeef',
                timeout_s=2.0,
                interval_s=0.05,
                cmd_runner=fake_cmd,
                sha_fn=lambda _p: 'deadbeef',
                worker_probe_fn=lambda: (True, {'id': '1', 'ok': True}, None),
                clock=lambda: clock_val['t'],
                sleep=lambda dt: clock_val.__setitem__('t', clock_val['t'] + dt),
            )
            self.assertEqual(w_res['stage'], 'restart-worker')
            self.assertTrue((pathlib.Path(tmp) / 'worker-restart.json').exists())

            def fail_helper_probe(user):
                raise RuntimeError('failed with SECRET_TOKEN_XYZ and rast_session=ABC123')

            with self.assertRaises(RuntimeError) as ctx:
                harness['restart_and_verify_helper'](
                    rec,
                    expected_sha256='deadbeef',
                    timeout_s=0.1,
                    interval_s=0.05,
                    cmd_runner=fake_cmd,
                    sha_fn=lambda _p: 'deadbeef',
                    status_probe_fn=fail_helper_probe,
                    clock=lambda: clock_val['t'],
                    sleep=lambda dt: clock_val.__setitem__('t', clock_val['t'] + dt),
                )
            rec.write_failure('restart-storage-helper', rec.entries[-1]['name'], ctx.exception)

            subchecks = json.loads((pathlib.Path(tmp) / 'subchecks.json').read_text())
            failure = json.loads((pathlib.Path(tmp) / 'verification-failure.json').read_text())
            self.assertEqual(subchecks[-1]['status'], 'fail')
            self.assertEqual(subchecks[-1]['stage'], 'restart-storage-helper')
            self.assertIn('traceback', failure)
            self.assertIn('ReadinessTimeoutError', failure['traceback'])
            self.assertNotIn('SECRET_TOKEN_XYZ', json.dumps(failure))
            self.assertNotIn('ABC123', json.dumps(failure))


def clock_state_bump(state):
    return state['t']


class MountinfoNormalizationTests(unittest.TestCase):
    def test_allows_verified_systemd_restart_artifacts_and_preserves_stacks(self):
        before = '\n'.join([
            make_line(10, 1, '8:2', '/', '/', 'rw,relatime', ['shared:1', 'master:1'], 'ext4', '/dev/sda2', 'rw'),
            make_line(11, 10, '0:54', '/', '/dev', 'ro,nosuid,noexec', ['shared:2'], 'tmpfs', 'tmpfs', 'rw'),
            make_line(12, 10, '0:29', '/systemd/inaccessible/dir', '/run/user', 'ro,nosuid,nodev,noexec', ['shared:3', 'master:5'], 'tmpfs', 'tmpfs', 'rw'),
            make_line(13, 10, '0:67', '/', '/run/user/112', 'rw,nosuid,nodev,relatime', ['shared:4', 'master:209'], 'tmpfs', 'tmpfs', 'rw,uid=112,gid=113'),
            make_line(14, 13, '0:70', '/', '/run/user/112/doc', 'rw,nosuid,nodev,relatime', ['shared:5', 'master:211'], 'fuse.portal', 'portal', 'rw,user_id=112'),
            make_line(15, 10, '8:17', '/', '/mnt/hdd2_HDD-1', 'rw,noatime', ['shared:6', 'master:765'], 'ext4', '/dev/sdb1', 'rw'),
            make_line(16, 10, '8:2', '/tmp/systemd-private-0123456789abcdef0123456789abcdef-rast.service-AAAA11/tmp', '/tmp', 'rw,nosuid,relatime', ['shared:7', 'master:1'], 'ext4', '/dev/sda2', 'rw'),
            make_line(17, 10, '0:21', '/', '/proc/sys/fs/binfmt_misc', 'rw,relatime', ['shared:8'], 'autofs', 'systemd-1', 'rw'),
            make_line(18, 17, '0:39', '/', '/proc/sys/fs/binfmt_misc', 'rw,nosuid,nodev,noexec,relatime', ['shared:9'], 'binfmt_misc', 'binfmt_misc', 'rw'),
        ])
        after = '\n'.join([
            make_line(110, 1, '8:2', '/', '/', 'rw,relatime', ['shared:91', 'master:1'], 'ext4', '/dev/sda2', 'rw'),
            make_line(111, 110, '0:61', '/', '/dev', 'ro,nosuid,noexec', ['shared:92'], 'tmpfs', 'tmpfs', 'rw'),
            make_line(112, 110, '0:29', '/systemd/inaccessible/dir', '/run/user', 'ro,nosuid,nodev,noexec', ['shared:93', 'master:5'], 'tmpfs', 'tmpfs', 'rw'),
            make_line(115, 110, '8:17', '/', '/mnt/hdd2_HDD-1', 'ro,nosuid,noatime', ['shared:96', 'master:765'], 'ext4', '/dev/sdb1', 'rw'),
            make_line(116, 110, '8:2', '/tmp/systemd-private-0123456789abcdef0123456789abcdef-rast.service-BBBB22/tmp', '/tmp', 'rw,nosuid,relatime', ['shared:97', 'master:1'], 'ext4', '/dev/sda2', 'rw'),
            make_line(117, 110, '0:21', '/', '/proc/sys/fs/binfmt_misc', 'rw,relatime', ['shared:98'], 'autofs', 'systemd-1', 'rw'),
            make_line(118, 117, '0:39', '/', '/proc/sys/fs/binfmt_misc', 'rw,nosuid,nodev,noexec,relatime', ['shared:99'], 'binfmt_misc', 'binfmt_misc', 'rw'),
        ])
        host_after = '\n'.join([
            make_line(125, 33, '0:67', '/', '/run/user/112', 'rw,nosuid,nodev,relatime', ['shared:209'], 'tmpfs', 'tmpfs', 'rw,uid=112,gid=113'),
            make_line(263, 125, '0:70', '/', '/run/user/112/doc', 'rw,nosuid,nodev,relatime', ['shared:211'], 'fuse.portal', 'portal', 'rw,user_id=112'),
        ])
        res = harness['normalize_and_compare_web_mountinfo'](
            before,
            after,
            host_after_text=host_after,
            read_write_paths=('/var/lib/rast', '/srv/rast'),
            unit_sandbox=SANDBOX_STRICT,
            rast_uid=996,
        )
        self.assertTrue(res['passed'], res)
        self.assertEqual(res['raw_before_count'], 9)
        self.assertEqual(res['raw_after_count'], 7)

    def test_rejects_loosening_writable_path_ro_and_unexpected_removals(self):
        base = '\n'.join([
            make_line(10, 1, '8:17', '/', '/mnt/hdd2_HDD-1', 'ro,nosuid,noatime', ['shared:1'], 'ext4', '/dev/sdb1', 'rw'),
            make_line(11, 1, '8:2', '/var/lib/rast', '/var/lib/rast', 'rw,nosuid,relatime', ['shared:2'], 'ext4', '/dev/sda2', 'rw'),
            make_line(12, 1, '0:21', '/', '/proc/sys/fs/binfmt_misc', 'rw,relatime', ['shared:3'], 'autofs', 'systemd-1', 'rw'),
            make_line(13, 12, '0:39', '/', '/proc/sys/fs/binfmt_misc', 'rw,nosuid,nodev,noexec,relatime', ['shared:4'], 'binfmt_misc', 'binfmt_misc', 'rw'),
        ])
        bad_after = '\n'.join([
            make_line(10, 1, '8:17', '/', '/mnt/hdd2_HDD-1', 'rw,nosuid,noatime', ['shared:1'], 'ext4', '/dev/sdb1', 'rw'),
            make_line(11, 1, '8:2', '/var/lib/rast', '/var/lib/rast', 'ro,nosuid,relatime', ['shared:2'], 'ext4', '/dev/sda2', 'rw'),
            make_line(12, 1, '0:21', '/', '/proc/sys/fs/binfmt_misc', 'rw,relatime', ['shared:3'], 'autofs', 'systemd-1', 'rw'),
        ])
        res = harness['normalize_and_compare_web_mountinfo'](
            base,
            bad_after,
            host_after_text='',
            read_write_paths=('/var/lib/rast', '/srv/rast'),
            unit_sandbox=SANDBOX_STRICT,
            rast_uid=996,
        )
        self.assertFalse(res['passed'])
        kinds = {v['kind'] for v in res['violations']}
        self.assertIn('mount_options_violation', kinds)
        self.assertIn('stacked_multiplicity_changed', kinds)

    def test_rejects_backing_source_or_device_change_and_unknown_optional_tag(self):
        before = make_line(10, 1, '8:17', '/', '/mnt/hdd2_HDD-1', 'rw,noatime', ['shared:1'], 'ext4', '/dev/sdb1', 'rw')
        bad_src = make_line(10, 1, '8:17', '/', '/mnt/hdd2_HDD-1', 'ro,nosuid,noatime', ['shared:1'], 'ext4', '/dev/sdc1', 'rw')
        res = harness['normalize_and_compare_web_mountinfo'](
            before, bad_src, host_after_text='', unit_sandbox=SANDBOX_STRICT, rast_uid=996
        )
        self.assertFalse(res['passed'])
        self.assertEqual(res['violations'][0]['kind'], 'mount_source_changed')

        unknown_tag = make_line(10, 1, '8:17', '/', '/mnt/hdd2_HDD-1', 'rw,noatime', ['weirdtag:99'], 'ext4', '/dev/sdb1', 'rw')
        with self.assertRaises(harness['HarnessError']):
            harness['parse_mountinfo'](unknown_tag)

    def test_rejects_removing_rast_own_runtime_mount(self):
        before = '\n'.join([
            make_line(12, 10, '0:29', '/systemd/inaccessible/dir', '/run/user', 'ro,nosuid,nodev,noexec', ['shared:3'], 'tmpfs', 'tmpfs', 'rw'),
            make_line(13, 10, '0:67', '/', '/run/user/996', 'rw,nosuid,nodev,relatime', ['shared:4'], 'tmpfs', 'tmpfs', 'rw,uid=996'),
        ])
        after = make_line(12, 10, '0:29', '/systemd/inaccessible/dir', '/run/user', 'ro,nosuid,nodev,noexec', ['shared:3'], 'tmpfs', 'tmpfs', 'rw')
        host_after = make_line(13, 10, '0:67', '/', '/run/user/996', 'rw,nosuid,nodev,relatime', ['shared:4'], 'tmpfs', 'tmpfs', 'rw,uid=996')
        res = harness['normalize_and_compare_web_mountinfo'](
            before, after, host_after_text=host_after, unit_sandbox=SANDBOX_STRICT, rast_uid=996
        )
        self.assertFalse(res['passed'])
        self.assertEqual(res['violations'][0]['kind'], 'mount_removed')

    def test_allows_only_verified_phase6_readwrite_mount_addition(self):
        backup_path = '/mnt/hdd2_HDD-1/backups/rast'
        root_mount = make_line(1, 0, '8:1', '/', '/', 'rw,relatime', [], 'ext4', '/dev/root', 'rw')
        disk_mount = make_line(2, 1, '8:17', '/', '/mnt/hdd2_HDD-1', 'rw,relatime', [], 'ext4', '/dev/sdb1', 'rw')
        backup_mount = make_line(
            3, 2, '8:17', '/backups/rast', backup_path, 'rw,nosuid,nodev', [],
            'ext4', '/dev/sdb1', 'rw',
        )
        before = root_mount + '\n' + disk_mount
        after = before + '\n' + backup_mount
        host_after = root_mount + '\n' + disk_mount
        allowed = harness['normalize_and_compare_web_mountinfo'](
            before,
            after,
            host_after_text=host_after,
            read_write_paths=(backup_path,),
            unit_sandbox=SANDBOX_STRICT,
            allow_new_readwrite_paths=(backup_path,),
        )
        self.assertTrue(allowed['passed'], allowed['violations'])
        self.assertEqual(allowed['allowed_artifacts'][0]['mount_point'], backup_path)

        rejected = harness['normalize_and_compare_web_mountinfo'](
            before,
            after,
            host_after_text=host_after,
            read_write_paths=(backup_path,),
            unit_sandbox=SANDBOX_STRICT,
        )
        self.assertFalse(rejected['passed'])
        self.assertEqual(rejected['violations'][0]['kind'], 'mount_added')

    def test_dry_run_cli_passes(self):
        res = harness['run_dry_run']()
        self.assertEqual(res['dry_run'], 'PASS')
        self.assertGreaterEqual(res['subchecks_recorded'], 8)


class ValidatorDeploymentTests(unittest.TestCase):
    def test_coexistence_endpoint_contract_both_directions(self):
        check = harness['check_docker_available']
        http = mock.Mock(return_value=({'dockerAvailable': True}, None))
        self.assertTrue(check(http)['dockerAvailable'])
        http.assert_called_once_with('GET', '/api/admin/storage/casaos', expected=200)
        for report in ({'features': {'dockerAvailable': True}}, {'dockerAvailable': False},
                       {'dockerAvailable': 1}, {}):
            with self.subTest(report=report), self.assertRaises(harness['HarnessError']):
                check(mock.Mock(return_value=(report, None)))
        http.reset_mock()
        with self.assertRaises(harness['HarnessError']):
            check(http, endpoint='/api/bootstrap')
        http.assert_not_called()

    def test_snapshot_hashes_required_and_drift_rejected(self):
        before = {key: {} for key in ('containers', 'services', 'identities', 'tables',
                                      'migrations', 'hashes', 'directory_metadata',
                                      'unit_sandbox', 'mountinfo')}
        before['tables']['app_shortcuts'] = [{'id': str(i)} for i in range(4)]
        before['established_8720'] = 0
        before['casaos_journal'] = {'fatal_count': 0}
        before['containers'] = [{'state': {'Running': i < 7}} for i in range(10)]
        check = harness['check_pre_swap_snapshot']
        check(before, json.loads(json.dumps(before)))
        wrong = json.loads(json.dumps(before))
        wrong['files'] = wrong.pop('hashes')
        with self.assertRaises(harness['HarnessError']):
            check(before, wrong)
        wrong = json.loads(json.dumps(before))
        wrong['hashes']['binary'] = 'changed'
        with self.assertRaises(harness['HarnessError']):
            check(before, wrong)

    def test_rollback_validates_metadata_before_stop_and_restores_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            live_db = root / 'live.db'
            config = root / 'live.toml'
            config.write_text('fixture')
            binary = root / 'rast.previous'
            binary.write_bytes(b'old binary')
            (root / 'rast.toml').write_text('fixture')
            with sqlite3.connect(root / 'rast.db') as conn:
                conn.execute('CREATE TABLE fixture (id INTEGER)')
            before = {'hashes': {str(harness['LIVE_BIN']): harness['file_sha256'](binary),
                                 str(config): harness['file_sha256'](config)},
                      'migrations': [{'version': 42}], 'tables': {'app_shortcuts': []}}
            (root / 'before.json').write_text(json.dumps(before))
            meta = {'db_sha256': harness['file_sha256'](root / 'rast.db'),
                    'config_sha256': harness['file_sha256'](root / 'rast.toml')}
            commands = mock.Mock(return_value=subprocess.CompletedProcess([], 0, 'active\n', ''))
            patches = {'DB_PATH': live_db, 'CONFIG_PATH': config, 'run_cmd': commands,
                       'atomic_replace_binary': mock.Mock(), 'wait_for_healthz': lambda **kw: {},
                       'wait_until': lambda *a, **kw: {'detail': {'pid': '123'}},
                       '_probe_storage_status_as': lambda user: (False, {'exit': 3, 'helper_on': False}, None),
                       'read_schema_state': lambda: {'version': 42, 'app_shortcuts': True, 'quick_check': 'ok'}}
            with mock.patch.dict(harness['perform_rollback'].__globals__, patches):
                for invalid in (None, {'uid': 0, 'gid': 0}, {'uid': True, 'gid': 0, 'mode': 384}):
                    meta['db_metadata'] = invalid
                    (root / 'backup.json').write_text(json.dumps(meta))
                    with self.assertRaises(harness['HarnessError']):
                        harness['perform_rollback'](root, binary, 'offline regression')
                    commands.assert_not_called()
                meta['db_metadata'] = {'uid': os.getuid(), 'gid': os.getgid(), 'mode': 0o640}
                (root / 'backup.json').write_text(json.dumps(meta))
                harness['perform_rollback'](root, binary, 'offline regression')
                self.assertEqual(live_db.stat().st_mode & 0o7777, 0o640)
                self.assertEqual(live_db.stat().st_uid, os.getuid())
                self.assertEqual(live_db.stat().st_gid, os.getgid())
                self.assertEqual(commands.call_args_list[0].args[:2], ('systemctl', 'stop'))
                self.assertEqual(commands.call_args_list[1].args[:2], ('systemctl', 'start'))
                self.assertTrue((root / 'rollback.json').exists())
                rb_data = json.loads((root / 'rollback.json').read_text())
                self.assertEqual(rb_data['preservation_errors'], [])
                self.assertEqual(rb_data['services']['rast.service'], 'active')

    def test_rollback_collects_preservation_errors_on_oserror_and_revives_units(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            live_db = root / 'live.db'
            live_db.write_text('forward data')
            config = root / 'live.toml'
            config.write_text('fixture')
            binary = root / 'rast.previous'
            binary.write_bytes(b'old binary')
            (root / 'rast.toml').write_text('fixture')
            with sqlite3.connect(root / 'rast.db') as conn:
                conn.execute('CREATE TABLE fixture (id INTEGER)')
            before = {'hashes': {str(harness['LIVE_BIN']): harness['file_sha256'](binary),
                                 str(config): harness['file_sha256'](config)},
                      'migrations': [{'version': 42}], 'tables': {'app_shortcuts': []}}
            (root / 'before.json').write_text(json.dumps(before))
            meta = {'db_sha256': harness['file_sha256'](root / 'rast.db'),
                    'config_sha256': harness['file_sha256'](root / 'rast.toml'),
                    'db_metadata': {'uid': os.getuid(), 'gid': os.getgid(), 'mode': 0o640}}
            (root / 'backup.json').write_text(json.dumps(meta))
            commands = mock.Mock(return_value=subprocess.CompletedProcess([], 0, 'active\n', ''))
            orig_copy = shutil.copy2
            def failing_copy(src, dst, *args, **kwargs):
                if 'rollback-forward-rast.db' in str(dst):
                    raise OSError('simulated disk full during forward DB preservation')
                return orig_copy(src, dst, *args, **kwargs)
            patches = {'DB_PATH': live_db, 'CONFIG_PATH': config, 'run_cmd': commands,
                       'atomic_replace_binary': mock.Mock(), 'wait_for_healthz': lambda **kw: {},
                       'wait_until': lambda *a, **kw: {'detail': {'pid': '123'}},
                       '_probe_storage_status_as': lambda user: (False, {'exit': 3, 'helper_on': False}, None),
                       'read_schema_state': lambda: {'version': 42, 'app_shortcuts': True, 'quick_check': 'ok'},
                       'shutil': mock.Mock(copy2=failing_copy)}
            with mock.patch.dict(harness['perform_rollback'].__globals__, patches):
                harness['perform_rollback'](root, binary, 'test preservation error')
            rb_data = json.loads((root / 'rollback.json').read_text())
            self.assertEqual(len(rb_data['preservation_errors']), 1)
            self.assertEqual(rb_data['preservation_errors'][0]['file'], 'rollback-forward-rast.db')
            self.assertEqual(commands.call_args_list[0].args[:2], ('systemctl', 'stop'))
            self.assertEqual(commands.call_args_list[1].args[:2], ('systemctl', 'start'))

    def test_rollback_guarantees_units_started_in_finally_on_replace_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            live_db = root / 'live.db'
            config = root / 'live.toml'
            config.write_text('fixture')
            binary = root / 'rast.previous'
            binary.write_bytes(b'old binary')
            (root / 'rast.toml').write_text('fixture')
            with sqlite3.connect(root / 'rast.db') as conn:
                conn.execute('CREATE TABLE fixture (id INTEGER)')
            before = {'hashes': {str(harness['LIVE_BIN']): harness['file_sha256'](binary),
                                 str(config): harness['file_sha256'](config)},
                      'migrations': [{'version': 42}], 'tables': {'app_shortcuts': []}}
            (root / 'before.json').write_text(json.dumps(before))
            meta = {'db_sha256': harness['file_sha256'](root / 'rast.db'),
                    'config_sha256': harness['file_sha256'](root / 'rast.toml'),
                    'db_metadata': {'uid': os.getuid(), 'gid': os.getgid(), 'mode': 0o640}}
            (root / 'backup.json').write_text(json.dumps(meta))
            commands = mock.Mock(return_value=subprocess.CompletedProcess([], 0, 'active\n', ''))
            patches = {'DB_PATH': live_db, 'CONFIG_PATH': config, 'run_cmd': commands,
                       'atomic_replace_binary': mock.Mock(side_effect=RuntimeError('atomic replace failed')),
                       'wait_for_healthz': lambda **kw: {},
                       'wait_until': lambda *a, **kw: {'detail': {'pid': '123'}},
                       '_probe_storage_status_as': lambda user: (False, {'exit': 3, 'helper_on': False}, None),
                       'read_schema_state': lambda: {'version': 42, 'app_shortcuts': True, 'quick_check': 'ok'}}
            with mock.patch.dict(harness['perform_rollback'].__globals__, patches):
                with self.assertRaisesRegex(RuntimeError, 'atomic replace failed'):
                    harness['perform_rollback'](root, binary, 'test replace failure')
            self.assertEqual(commands.call_args_list[0].args[:2], ('systemctl', 'stop'))
            self.assertEqual(commands.call_args_list[1].args[:2], ('systemctl', 'start'))

    def test_rollback_fails_if_unit_not_active(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            live_db = root / 'live.db'
            config = root / 'live.toml'
            config.write_text('fixture')
            binary = root / 'rast.previous'
            binary.write_bytes(b'old binary')
            (root / 'rast.toml').write_text('fixture')
            with sqlite3.connect(root / 'rast.db') as conn:
                conn.execute('CREATE TABLE fixture (id INTEGER)')
            before = {'hashes': {str(harness['LIVE_BIN']): harness['file_sha256'](binary),
                                 str(config): harness['file_sha256'](config)},
                      'migrations': [{'version': 42}], 'tables': {'app_shortcuts': []}}
            (root / 'before.json').write_text(json.dumps(before))
            meta = {'db_sha256': harness['file_sha256'](root / 'rast.db'),
                    'config_sha256': harness['file_sha256'](root / 'rast.toml'),
                    'db_metadata': {'uid': os.getuid(), 'gid': os.getgid(), 'mode': 0o640}}
            (root / 'backup.json').write_text(json.dumps(meta))
            def cmd_runner(*args, **kwargs):
                if args[:2] == ('systemctl', 'is-active') and args[2] == 'rast-worker.service':
                    return subprocess.CompletedProcess([], 0, 'failed\n', '')
                return subprocess.CompletedProcess([], 0, 'active\n', '')
            patches = {'DB_PATH': live_db, 'CONFIG_PATH': config, 'run_cmd': cmd_runner,
                       'atomic_replace_binary': mock.Mock(), 'wait_for_healthz': lambda **kw: {},
                       'wait_until': lambda *a, **kw: {'detail': {'pid': '123'}},
                       '_probe_storage_status_as': lambda user: (False, {'exit': 3, 'helper_on': False}, None),
                       'read_schema_state': lambda: {'version': 42, 'app_shortcuts': True, 'quick_check': 'ok'}}
            with mock.patch.dict(harness['perform_rollback'].__globals__, patches):
                with self.assertRaisesRegex(harness['HarnessError'], 'unit rast-worker.service is not active'):
                    harness['perform_rollback'](root, binary, 'test inactive unit')

    def test_validator_verify_preserves_four_shortcuts_and_rolls_back_on_h6_failure(self):
        for h6_passed in (True, False):
            with self.subTest(h6_passed=h6_passed), tempfile.TemporaryDirectory() as tmp:
                root = pathlib.Path(tmp)
                shortcuts = [{'id': str(i), 'url': f'http://192.0.2.1:{8000+i}/'} for i in range(4)]
                for name, data in {'before.json': {'tables': {'app_shortcuts': shortcuts}},
                                   'deployment.json': {'sha256': 'candidate'},
                                   'backup.json': {'profile': 'validator-fix'}}.items():
                    (root / name).write_text(json.dumps(data))
                requests = []
                class Connection:
                    def __init__(self, *args, **kwargs):
                        pass
                    def request(self, method, path, **kwargs):
                        requests.append((method, path))
                        self.path = path
                    def getresponse(self):
                        path = self.path
                        if path == '/api/auth/login':
                            data = {'csrfToken': 'offline-csrf'}
                        elif path == '/api/admin/storage/casaos':
                            data = {'dockerAvailable': True}
                        elif path == '/api/admin/app-shortcuts':
                            data = {'items': shortcuts}
                        else:
                            data = {'app': path.rsplit('/', 1)[-1], 'services': [{}]}
                        status = dict(harness['H5_EXPECTATIONS']).get(path.rsplit('/', 1)[-1], 200)
                        return mock.Mock(status=status, read=lambda size: json.dumps(data).encode(),
                                         headers=mock.Mock(get_all=lambda name: ['rast_session=offline-cookie']))
                    def close(self):
                        pass
                compare = mock.Mock(return_value={'passed': h6_passed, 'passed_count': 16 if h6_passed else 15,
                                                   'total_count': 16, 'checks': {'web_mountinfo_normalized': h6_passed}})
                rollback = mock.Mock()
                patches = {'restart_and_verify_worker': mock.Mock(), 'restart_and_verify_helper': mock.Mock(),
                           'capture_snapshot': mock.Mock(return_value={}), 'compare_snapshots': compare,
                           'perform_rollback': rollback}
                with mock.patch.dict(harness['verify_live'].__globals__, patches), \
                        mock.patch.object(harness['http'].client, 'HTTPConnection', Connection):
                    if h6_passed:
                        result = harness['verify_live'](root, root / 'rast.previous',
                                                        creds={'username': 'offline', 'password': 'offline'})
                        self.assertEqual(result['result'], 'PASS')
                        self.assertEqual(result['shortcuts'], [row['url'] for row in shortcuts])
                        rollback.assert_not_called()
                    else:
                        with self.assertRaises(harness['HarnessError']):
                            harness['verify_live'](root, root / 'rast.previous',
                                                   creds={'username': 'offline', 'password': 'offline'})
                        rollback.assert_called_once()
                self.assertEqual(compare.call_args.kwargs['expected_shortcuts'], 4)
                self.assertTrue(compare.call_args.kwargs['preserve_shortcuts'])
                self.assertFalse(compare.call_args.kwargs['allow_phase6_backup_mount'])
                self.assertIn(('GET', '/api/admin/storage/casaos/apps/anaconda3'), requests)
                self.assertFalse(any(method != 'GET' for method, path in requests if path != '/api/auth/login'))
                self.assertFalse(any(path == '/api/bootstrap' for method, path in requests))

    def test_deploy_writes_complete_rollback_metadata_before_swap_failure(self):
        import os
        import shutil
        import sqlite3
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            evidence = root / 'evidence'
            evidence.mkdir()
            live, candidate, config, db = (root / name for name in ('live', 'candidate', 'config', 'db'))
            live.write_bytes(b'old binary')
            candidate.write_bytes(b'new binary')
            config.write_text('unchanged config')
            sqlite3.connect(db).close()
            db.chmod(0o640)
            before = {'hashes': {str(live): harness['file_sha256'](live)}}
            (evidence / 'before.json').write_text(json.dumps(before))
            schema = {'version': 42, 'app_shortcuts': True, 'quick_check': 'ok'}
            rollback = mock.Mock()
            g = harness['deploy_binary'].__globals__
            with mock.patch.dict(g, {
                'LIVE_BIN': live, 'CONFIG_PATH': config, 'DB_PATH': db,
                'run_cmd': mock.Mock(return_value=mock.Mock(stdout='')),
                'read_schema_state': lambda: schema,
                'sqlite_consistent_backup': lambda dest: shutil.copy2(db, dest),
                'atomic_replace_binary': mock.Mock(side_effect=RuntimeError('swap failed')),
                'perform_rollback': rollback,
            }):
                with self.assertRaisesRegex(RuntimeError, 'swap failed'):
                    harness['deploy_binary'](evidence, candidate, root / 'old-bin')
                meta = json.loads((evidence / 'backup.json').read_text())
                self.assertEqual(meta['db_metadata'], {'uid': os.getuid(), 'gid': os.getgid(), 'mode': 0o640})
                harness['validate_rollback_backup'](evidence, root / 'old-bin', before)
                self.assertTrue(meta['final_db_snapshot_web_stopped'])
                rollback.assert_called_once()

    def test_web_mount_propagation_loss_still_fails(self):
        before = make_line(1, 0, '0:86', '/', '/var/snap/lxd/common/ns',
                           'ro,nosuid,relatime', ['shared:1102', 'master:1089'], 'tmpfs', 'tmpfs', 'rw')
        after = make_line(2, 0, '0:86', '/', '/var/snap/lxd/common/ns',
                          'ro,nosuid,relatime', ['shared:958'], 'tmpfs', 'tmpfs', 'rw')
        result = harness['normalize_and_compare_web_mountinfo'](
            before, after, host_after_text=after, unit_sandbox=SANDBOX_STRICT)
        self.assertFalse(result['passed'])
        self.assertTrue(result['violations'])


if __name__ == '__main__':
    unittest.main()
