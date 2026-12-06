#!/usr/bin/env python3
"""Live deploy, readiness, mountinfo normalization, verification, and rollback harness."""
import argparse
import datetime
import glob
import hashlib
import http.client
import json
import os
import pathlib
import pwd
import re
import stat
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import traceback
from collections import defaultdict
from urllib.parse import urlsplit

LIVE_BIN = pathlib.Path('/usr/local/bin/rast')
ORIG_BACKUP_BIN = pathlib.Path('/usr/local/bin/rast.v0.11.0-orig')
DB_PATH = pathlib.Path('/var/lib/rast/rast.db')
CONFIG_PATH = pathlib.Path('/etc/rast/rast.toml')
WORKER_SOCKET = '/run/rast/worker.sock'
BASE_HOST = '192.168.100.40'
BASE_PORT = 8720
PHASE6_BACKUP_DIR = pathlib.Path('/mnt/hdd2_HDD-1/backups/rast')
PHASE6_RECOVERY_EVIDENCE_DIR = pathlib.Path('/mnt/hdd2_HDD-1/backups/rast-phase6-20261206')
PHASE6_DROPIN_PATHS = {
    'rast.service': pathlib.Path('/etc/systemd/system/rast.service.d/phase6-backup.conf'),
    'rast-storage-helper.service': pathlib.Path(
        '/etc/systemd/system/rast-storage-helper.service.d/phase6-backup.conf'
    ),
}
PHASE6_DATA_EXCLUDES = (
    'AppData/obsidian/config/.XDG/.obsidian-cli.sock',
    'AppData/obsidian/config/.XDG/wayland-1',
    'AppData/pycharm/config/.XDG/wayland-0',
    'AppData/pycharm/config/.XDG/wayland-1',
    'AppData/big-bear-seerr/config/logs/.machinelogs.json',
    'AppData/big-bear-seerr/config/logs/seerr.log',
    'AppData/obsidian/config/.XDG/selkies-cups/bin/daemon',
    'AppData/obsidian/config/.XDG/selkies-cups/bin/filter',
)

MONITORED_UNITS = (
    'casaos.service',
    'casaos-app-management.service',
    'casaos-local-storage.service',
    'casaos-gateway.service',
    'casaos-message-bus.service',
    'casaos-user-service.service',
    'docker.service',
    'smbd.service',
    'nmbd.service',
    'rast.service',
    'rast-terminal.service',
    'rast-worker.service',
    'rast-storage-helper.service',
)
RAST_UNITS = ('rast.service', 'rast-worker.service', 'rast-storage-helper.service')
H5_EXPECTATIONS = (
    ('anaconda3', 200),
    ('prowlarr', 200),
    ('gopeed', 200),
    ('multica', 200),
    ('alist', 400),
    ('big-bear-dockhand', 400),
)
KNOWN_PROPAGATION_TAGS = {'shared', 'master', 'propagate_from', 'unbindable'}
RUNTIME_USER_MOUNT_RE = re.compile(r'^/run/user/(?P<uid>\d+)(?:/doc)?$')
PRIVATE_TMP_ROOT_RE = re.compile(
    r'^/(?:var/)?tmp/systemd-private-[0-9a-f]{32}-rast\.service-[A-Za-z0-9]+/tmp$'
)
DEFAULT_READ_WRITE_PATHS = ('/var/lib/rast', '/srv/rast')
RUNTIME_WRITABLE_PATHS = ('/tmp', '/var/tmp', '/run/rast', '/run/lock')
DIAGNOSTICS = (
    'permission denied',
    'no such file or directory',
    'connection refused',
    'connection reset',
    'timed out',
    'cannot connect to the storage helper',
    'storage helper is not installed',
    'unauthorized',
    'forbidden',
    'invalid credentials',
    'account is locked',
    'too many requests',
    'not found',
    'unavailable',
    'invalid json',
    'unknown field',
    'failed to parse',
    'cannot read',
    'cannot open',
    'bad request',
    'internal server error',
    'unsupported',
    'missing',
    'invalid',
)


class HarnessError(RuntimeError):
    """Structured failure raised by a harness gate."""


class ReadinessTimeoutError(HarnessError):
    """Raised when a service fails to reach ready state within timeout."""


def now_iso():
    return datetime.datetime.now().astimezone().isoformat()


def redact_text(text, secrets=()):
    value = '' if text is None else str(text)
    for secret in secrets:
        if secret:
            value = value.replace(secret, '<REDACTED>')
    value = re.sub(r'rast_session=[^;\s"\']+', 'rast_session=<REDACTED>', value)
    return value


def error_summary(raw):
    try:
        value = json.loads(raw)
    except (ValueError, UnicodeError):
        return {'format': 'non-json', 'diagnostics': [], 'detail': 'omitted'}
    texts = []
    if isinstance(value, dict):
        for key in ('error', 'message', 'detail', 'reason'):
            item = value.get(key)
            if isinstance(item, str):
                texts.append(item.lower())
    joined = '\n'.join(texts)
    found = [phrase for phrase in DIAGNOSTICS if phrase in joined]
    return {'format': 'json', 'diagnostics': found}


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def run_cmd(*args, input_text=None, check=True, timeout=30, secrets=()):
    proc = subprocess.run(
        args,
        input=input_text,
        text=True,
        capture_output=True,
        timeout=timeout,
    )
    if check and proc.returncode != 0:
        stderr_snippet = redact_text(proc.stderr.strip()[:400], secrets)
        stdout_snippet = redact_text(proc.stdout.strip()[:200], secrets)
        raise HarnessError(
            f'command {args[0]} exited {proc.returncode}: '
            f'stderr={stderr_snippet!r} stdout={stdout_snippet!r}'
        )
    return proc


class SubcheckRecorder:
    def __init__(self, evidence_dir, secrets=()):
        self.evidence_dir = pathlib.Path(evidence_dir)
        self.evidence_dir.mkdir(parents=True, exist_ok=True)
        self.secrets = list(secrets)
        self.entries = []
        self.best_effort = False
        self.persistence_errors = []

    def add_secret(self, value):
        if value and value not in self.secrets:
            self.secrets.append(value)

    def save_json(self, filename, data):
        target = self.evidence_dir / filename
        tmp = target.with_name(f'.{target.name}.tmp.{os.getpid()}')
        try:
            tmp.write_text(json.dumps(data, indent=2))
            os.chmod(tmp, 0o600)
            os.replace(tmp, target)
        except OSError as exc:
            if not self.best_effort:
                raise
            self.persistence_errors.append({'file': filename, 'error': type(exc).__name__})
        return target

    def record(self, name, stage, status, *, detail=None, duration_ms=0.0, exc=None):
        entry = {
            'index': len(self.entries) + 1,
            'name': name,
            'stage': stage,
            'status': status,
            'timestamp': now_iso(),
            'duration_ms': round(duration_ms, 2),
        }
        if detail is not None:
            entry['detail'] = detail
        if exc is not None:
            entry['exception_type'] = type(exc).__name__
            entry['error_message'] = redact_text(str(exc), self.secrets)
            entry['traceback'] = redact_text(
                ''.join(traceback.format_exception(type(exc), exc, exc.__traceback__)),
                self.secrets,
            )
        self.entries.append(entry)
        self.save_json('subchecks.json', self.entries)
        return entry

    def run_check(self, name, stage, fn):
        started = time.monotonic()
        try:
            detail = fn()
        except BaseException as exc:
            elapsed_ms = (time.monotonic() - started) * 1000.0
            self.record(name, stage, 'fail', duration_ms=elapsed_ms, exc=exc)
            raise
        elapsed_ms = (time.monotonic() - started) * 1000.0
        self.record(name, stage, 'pass', detail=detail, duration_ms=elapsed_ms)
        return detail

    def write_failure(self, stage, failed_subcheck, exc):
        payload = {
            'time': now_iso(),
            'stage': stage,
            'failed_subcheck': failed_subcheck,
            'exception_type': type(exc).__name__,
            'message': redact_text(str(exc), self.secrets),
            'traceback': redact_text(
                ''.join(traceback.format_exception(type(exc), exc, exc.__traceback__)),
                self.secrets,
            ),
            'subchecks_total': len(self.entries),
            'subchecks_passed': sum(1 for e in self.entries if e['status'] == 'pass'),
            'subchecks_failed': sum(1 for e in self.entries if e['status'] == 'fail'),
        }
        return self.save_json('verification-failure.json', payload)


def wait_until(
    probe_fn,
    *,
    timeout_s=15.0,
    interval_s=0.1,
    label='readiness',
    clock=time.monotonic,
    sleep=time.sleep,
):
    """Poll probe_fn() -> (ready: bool, detail: Any, err: str | None) until ready."""
    deadline = clock() + timeout_s
    start = clock()
    attempts = 0
    errors_seen = []
    last_detail = None
    while True:
        attempts += 1
        try:
            ready, detail, err = probe_fn()
            last_detail = detail
            if ready:
                return {
                    'label': label,
                    'attempts': attempts,
                    'elapsed_ms': round((clock() - start) * 1000.0, 2),
                    'detail': detail,
                    'transient_errors': errors_seen[-5:],
                }
            if err and (not errors_seen or errors_seen[-1] != err):
                errors_seen.append(err)
        except Exception as exc:
            msg = f'{type(exc).__name__}: {exc}'
            if not errors_seen or errors_seen[-1] != msg:
                errors_seen.append(msg)
        now = clock()
        if now >= deadline:
            raise ReadinessTimeoutError(
                f'{label} timed out after {attempts} attempts '
                f'({round((now - start) * 1000.0, 1)}ms); '
                f'last_detail={last_detail!r}; errors={errors_seen[-5:]!r}'
            )
        sleep(min(interval_s, max(0.0, deadline - now)))


def _decode_mountinfo_field(raw):
    # /proc/<pid>/mountinfo encodes space, tab, newline, and backslash as octal escapes.
    return re.sub(r'\\([0-7]{3})', lambda m: chr(int(m.group(1), 8)), raw)


def parse_mountinfo(text):
    records = []
    for line_no, raw_line in enumerate(text.splitlines(), 1):
        line = raw_line.strip()
        if not line:
            continue
        if ' - ' not in line:
            raise HarnessError(f'malformed mountinfo line {line_no}: missing separator')
        left, right = line.split(' - ', 1)
        left_parts = left.split()
        right_parts = right.split()
        if len(left_parts) < 6 or len(right_parts) < 2:
            raise HarnessError(f'malformed mountinfo line {line_no}: insufficient fields')
        opt_tags = []
        for token in left_parts[6:]:
            tag = token.split(':', 1)[0]
            if tag not in KNOWN_PROPAGATION_TAGS:
                raise HarnessError(f'unknown optional mountinfo tag {tag!r} on line {line_no}')
            opt_tags.append(tag)
        records.append({
            'mount_id': left_parts[0],
            'parent_id': left_parts[1],
            'maj_min': left_parts[2],
            'root': _decode_mountinfo_field(left_parts[3]),
            'mount_point': _decode_mountinfo_field(left_parts[4]),
            'mount_options': tuple(left_parts[5].split(',')) if left_parts[5] else (),
            'optional_tags': tuple(opt_tags),
            'fs_type': right_parts[0],
            'mount_source': _decode_mountinfo_field(right_parts[1]),
            'super_options': tuple(right_parts[2].split(',')) if len(right_parts) > 2 else (),
        })
    return records


def _extract_uid_from_id_output(id_line):
    match = re.search(r'uid=(\d+)', id_line or '')
    return int(match.group(1)) if match else None


def _is_under_any(path, prefixes):
    return any(path == p or path.startswith(p.rstrip('/') + '/') for p in prefixes)


def _options_transition_allowed(before_opts, after_opts, mount_point, read_write_paths, sandbox_strict):
    if before_opts == after_opts:
        return True, None
    if not sandbox_strict:
        return False, 'option change rejected because ProtectSystem=strict is not active'
    if _is_under_any(mount_point, tuple(read_write_paths) + RUNTIME_WRITABLE_PATHS):
        return False, f'option change on writable path {mount_point} is forbidden'
    bset = set(before_opts)
    aset = set(after_opts)
    if 'ro' in bset and 'rw' in aset:
        return False, f'mount loosened ro->rw on {mount_point}'
    for hardening in ('nosuid', 'nodev', 'noexec'):
        if hardening in bset and hardening not in aset:
            return False, f'mount dropped hardening option {hardening} on {mount_point}'
    if bset - aset - {'rw'}:
        return False, f'mount dropped unexpected options {sorted(bset - aset)} on {mount_point}'
    extra = aset - bset
    allowed_extra = {'ro', 'nosuid'}
    if extra - allowed_extra:
        return False, f'mount added unexpected options {sorted(extra - allowed_extra)} on {mount_point}'
    if 'rw' in bset and 'rw' not in aset and 'ro' not in aset:
        return False, f'mount lost rw without ro on {mount_point}'
    if 'rw' in bset and 'ro' in aset:
        return True, 'protect_system_strict_ro_tightening'
    if extra <= {'nosuid'}:
        return True, 'protect_system_strict_nosuid_tightening'
    return False, f'unsupported option delta {before_opts} -> {after_opts}'


def normalize_and_compare_web_mountinfo(
    before_text,
    after_text,
    *,
    host_after_text,
    read_write_paths=DEFAULT_READ_WRITE_PATHS,
    unit_sandbox=None,
    rast_uid=None,
    allow_new_readwrite_paths=(),
):
    """Compare web service mountinfo strictly, allowing only verified systemd restart artifacts."""
    sandbox = unit_sandbox or {}
    sandbox_strict = sandbox.get('ProtectSystem') == 'strict'
    sandbox_home = sandbox.get('ProtectHome') == 'yes'
    sandbox_tmp = sandbox.get('PrivateTmp') == 'yes'
    sandbox_dev = sandbox.get('PrivateDevices') == 'yes'

    before_recs = parse_mountinfo(before_text)
    after_recs = parse_mountinfo(after_text)
    host_after_recs = parse_mountinfo(host_after_text)
    host_by_path = defaultdict(list)
    for rec in host_after_recs:
        host_by_path[rec['mount_point']].append(rec)

    before_by_path = defaultdict(list)
    after_by_path = defaultdict(list)
    for rec in before_recs:
        before_by_path[rec['mount_point']].append(rec)
    for rec in after_recs:
        after_by_path[rec['mount_point']].append(rec)

    run_user_masked = any(
        r['root'] == '/systemd/inaccessible/dir' for r in after_by_path.get('/run/user', [])
    )

    allowed_artifacts = []
    violations = []
    all_paths = sorted(set(before_by_path) | set(after_by_path))

    for path in all_paths:
        b_list = before_by_path.get(path, [])
        a_list = after_by_path.get(path, [])
        if not a_list:
            m = RUNTIME_USER_MOUNT_RE.match(path)
            host_matches = host_by_path.get(path, [])
            if (
                m
                and sandbox_home
                and run_user_masked
                and rast_uid is not None
                and int(m.group('uid')) != rast_uid
                and len(b_list) == 1
                and b_list[0]['fs_type'] in {'tmpfs', 'fuse.portal'}
                and bool(host_matches)
            ):
                allowed_artifacts.append({
                    'kind': 'protect_home_ephemeral_user_session_masked',
                    'mount_point': path,
                    'fs_type': b_list[0]['fs_type'],
                    'uid': int(m.group('uid')),
                })
            else:
                violations.append({'kind': 'mount_removed', 'mount_point': path, 'count': len(b_list)})
            continue

        if not b_list:
            permitted = set(allow_new_readwrite_paths)
            host_ancestors = [
                rec for rec in host_after_recs
                if path == rec['mount_point'] or path.startswith(rec['mount_point'].rstrip('/') + '/')
            ]
            host_parent = max(host_ancestors, key=lambda rec: len(rec['mount_point']), default=None)
            if (
                path in permitted
                and path in set(read_write_paths)
                and sandbox_strict
                and len(a_list) == 1
                and host_parent is not None
                and a_list[0]['maj_min'] == host_parent['maj_min']
                and a_list[0]['fs_type'] == host_parent['fs_type']
                and a_list[0]['mount_source'] == host_parent['mount_source']
                and 'rw' in a_list[0]['mount_options']
            ):
                allowed_artifacts.append({
                    'kind': 'systemd_readwrite_path_added',
                    'mount_point': path,
                })
            else:
                violations.append({'kind': 'mount_added', 'mount_point': path, 'count': len(a_list)})
            continue

        if len(b_list) != len(a_list):
            violations.append({
                'kind': 'stacked_multiplicity_changed',
                'mount_point': path,
                'before_count': len(b_list),
                'after_count': len(a_list),
            })
            continue

        for idx, (b, a) in enumerate(zip(b_list, a_list)):
            if b['fs_type'] != a['fs_type']:
                violations.append({
                    'kind': 'fs_type_changed',
                    'mount_point': path,
                    'stack_index': idx,
                    'before': b['fs_type'],
                    'after': a['fs_type'],
                })
                continue
            if b['mount_source'] != a['mount_source']:
                violations.append({
                    'kind': 'mount_source_changed',
                    'mount_point': path,
                    'stack_index': idx,
                    'before': b['mount_source'],
                    'after': a['mount_source'],
                })
                continue
            if b['super_options'] != a['super_options']:
                violations.append({
                    'kind': 'super_options_changed',
                    'mount_point': path,
                    'stack_index': idx,
                    'before': list(b['super_options']),
                    'after': list(a['super_options']),
                })
                continue
            if b['optional_tags'] != a['optional_tags']:
                violations.append({
                    'kind': 'propagation_mode_changed',
                    'mount_point': path,
                    'stack_index': idx,
                    'before': list(b['optional_tags']),
                    'after': list(a['optional_tags']),
                })
                continue

            if b['maj_min'] != a['maj_min']:
                if (
                    path == '/dev'
                    and sandbox_dev
                    and b['fs_type'] == 'tmpfs'
                    and b['mount_source'] == 'tmpfs'
                    and b['root'] == a['root'] == '/'
                ):
                    allowed_artifacts.append({
                        'kind': 'private_devices_tmpfs_recreated',
                        'mount_point': path,
                        'before_dev': b['maj_min'],
                        'after_dev': a['maj_min'],
                    })
                else:
                    violations.append({
                        'kind': 'device_maj_min_changed',
                        'mount_point': path,
                        'stack_index': idx,
                        'before': b['maj_min'],
                        'after': a['maj_min'],
                    })
                    continue

            if b['root'] != a['root']:
                if (
                    path in {'/tmp', '/var/tmp'}
                    and sandbox_tmp
                    and PRIVATE_TMP_ROOT_RE.match(b['root'])
                    and PRIVATE_TMP_ROOT_RE.match(a['root'])
                ):
                    allowed_artifacts.append({
                        'kind': 'private_tmp_recreated',
                        'mount_point': path,
                    })
                else:
                    violations.append({
                        'kind': 'mount_root_changed',
                        'mount_point': path,
                        'stack_index': idx,
                        'before': b['root'],
                        'after': a['root'],
                    })
                    continue

            ok_opts, opt_reason = _options_transition_allowed(
                b['mount_options'],
                a['mount_options'],
                path,
                read_write_paths,
                sandbox_strict,
            )
            if not ok_opts:
                violations.append({
                    'kind': 'mount_options_violation',
                    'mount_point': path,
                    'stack_index': idx,
                    'before': list(b['mount_options']),
                    'after': list(a['mount_options']),
                    'reason': opt_reason,
                })
            elif opt_reason:
                allowed_artifacts.append({
                    'kind': opt_reason,
                    'mount_point': path,
                    'before': list(b['mount_options']),
                    'after': list(a['mount_options']),
                })

    return {
        'passed': len(violations) == 0,
        'raw_equal': before_text == after_text,
        'raw_before_count': len(before_recs),
        'raw_after_count': len(after_recs),
        'allowed_artifacts_count': len(allowed_artifacts),
        'allowed_artifacts': allowed_artifacts,
        'violations': violations,
    }


def collect_unit_sandbox(unit='rast.service', cmd_runner=run_cmd):
    props = (
        'ProtectSystem',
        'ProtectHome',
        'PrivateTmp',
        'PrivateDevices',
        'ReadWritePaths',
    )
    args = ['systemctl', 'show', unit]
    for prop in props:
        args.extend(['-p', prop])
    out = cmd_runner(*args).stdout
    parsed = {}
    for line in out.splitlines():
        if '=' in line:
            k, v = line.split('=', 1)
            parsed[k] = v
    rw = tuple(parsed.get('ReadWritePaths', '').split())
    parsed['ReadWritePathsList'] = list(rw)
    return parsed


def capture_snapshot(out_path=None):
    now = now_iso()
    established = run_cmd('ss', '-Htn', 'state', 'established', f'( sport = :{BASE_PORT} )').stdout.splitlines()
    if established:
        raise HarnessError(f'QUIESCENCE FAILED: {len(established)} established connections on :{BASE_PORT}')

    services = {}
    for unit in MONITORED_UNITS:
        out = run_cmd(
            'systemctl',
            'show',
            unit,
            '-p',
            'MainPID',
            '-p',
            'NRestarts',
            '-p',
            'ActiveState',
            '-p',
            'SubState',
            '-p',
            'UnitFileState',
            '-p',
            'ExecMainStartTimestamp',
            '-p',
            'User',
            '-p',
            'Group',
        ).stdout
        services[unit] = dict(line.split('=', 1) for line in out.splitlines() if '=' in line)

    ids = run_cmd('docker', 'ps', '-aq', '--no-trunc').stdout.split()
    containers = []
    if ids:
        for c in json.loads(run_cmd('docker', 'inspect', *ids).stdout):
            labels = c['Config'].get('Labels') or {}
            containers.append({
                'id': c['Id'],
                'name': c['Name'],
                'image': c['Image'],
                'state': {
                    k: c['State'].get(k)
                    for k in (
                        'Status',
                        'Running',
                        'Paused',
                        'Restarting',
                        'Pid',
                        'StartedAt',
                        'FinishedAt',
                        'ExitCode',
                    )
                },
                'restart_count': c['RestartCount'],
                'restart_policy': c['HostConfig']['RestartPolicy'],
                'ports': c['NetworkSettings']['Ports'],
                'mounts': c['Mounts'],
                'compose_labels': {
                    k: v for k, v in labels.items() if k.startswith('com.docker.compose.')
                },
            })

    conn = sqlite3.connect(f'file:{DB_PATH}?mode=ro', uri=True)
    try:
        names = [
            r[0]
            for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        ]
        selected = [
            n
            for n in names
            if any(t in n for t in ('casa', 'storage', 'mount', 'smb_share', 'app_shortcut'))
            or n == 'shares'
        ]
        tables = {}
        for name in selected:
            cur = conn.execute(f'SELECT * FROM "{name}" ORDER BY rowid')
            cols = [c[0] for c in cur.description]
            tables[name] = [dict(zip(cols, row)) for row in cur.fetchall()]
        migrations = [
            {'version': r[0], 'success': r[1]}
            for r in conn.execute('SELECT version, success FROM _sqlx_migrations ORDER BY version')
        ]
        if not all(m['success'] for m in migrations):
            raise HarnessError('database contains incomplete migration entry')
    finally:
        conn.close()

    paths = [
        str(LIVE_BIN),
        str(ORIG_BACKUP_BIN),
        str(CONFIG_PATH),
        '/etc/fstab',
        '/etc/samba/smb.conf',
        '/etc/samba/smb.casa.conf',
    ]
    paths += glob.glob('/etc/casaos/*.conf')
    paths += glob.glob('/etc/systemd/system/rast*.service')
    paths += glob.glob('/var/lib/casaos/apps/*/docker-compose.y*ml')
    paths += glob.glob('/var/lib/casaos/apps/*/.env')
    casa_pid = services['casaos.service']['MainPID']
    if casa_pid and casa_pid != '0':
        paths.append(f'/proc/{casa_pid}/exe')
    hashes = {p: file_sha256(p) for p in sorted(set(paths)) if os.path.isfile(p)}

    web_pid = services['rast.service']['MainPID']
    mountinfo = {
        'host': pathlib.Path('/proc/1/mountinfo').read_text(),
        'web': pathlib.Path(f'/proc/{web_pid}/mountinfo').read_text(),
    }

    directory_metadata = {}
    for p in (
        '/DATA',
        '/DATA/AppData',
        '/var/lib/rast',
        '/run/rast',
        '/run/rast-storage',
        '/var/lib/casaos/apps',
        *glob.glob('/DATA/AppData/*'),
    ):
        if os.path.exists(p):
            st = os.stat(p)
            directory_metadata[p] = {
                'uid': st.st_uid,
                'gid': st.st_gid,
                'mode': oct(st.st_mode & 0o7777),
                'inode': st.st_ino,
                'dev': st.st_dev,
            }

    j_out = run_cmd('journalctl', '-u', 'casaos.service', '-b', '--no-pager', '-o', 'json').stdout
    journal = [json.loads(line) for line in j_out.splitlines() if line]
    fatal_re = re.compile(r'panic|fatal|segfault|core.dump|main process exited|failed with result', re.I)
    fatal = [
        entry
        for entry in journal
        if isinstance(entry.get('MESSAGE'), str) and fatal_re.search(entry['MESSAGE'])
    ]

    snapshot = {
        'time': now,
        'established_8720': len(established),
        'services': services,
        'unit_sandbox': collect_unit_sandbox('rast.service'),
        'containers': sorted(containers, key=lambda c: c['id']),
        'migrations': migrations,
        'tables': tables,
        'hashes': hashes,
        'mountinfo': mountinfo,
        'directory_metadata': directory_metadata,
        'identities': {u: run_cmd('id', u).stdout.strip() for u in ('rast', 'rast-worker', 'nobody')},
        'casaos_journal': {
            'entries': len(journal),
            'last_cursor': journal[-1].get('__CURSOR') if journal else None,
            'fatal_count': len(fatal),
        },
    }
    if out_path:
        target = pathlib.Path(out_path)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(snapshot, indent=2))
        os.chmod(target, 0o600)
    return snapshot


def _probe_unit_pid_hash(unit, *, expected_sha256, old_pid=None, cmd_runner=run_cmd, sha_fn=file_sha256):
    active = cmd_runner('systemctl', 'is-active', unit, check=False).stdout.strip()
    pid = cmd_runner('systemctl', 'show', unit, '-p', 'MainPID', '--value', check=False).stdout.strip()
    if active != 'active' or not pid or pid == '0':
        return False, {'active': active, 'pid': pid}, f'unit {unit} active={active} pid={pid}'
    if old_pid is not None and pid == str(old_pid):
        return False, {'active': active, 'pid': pid}, f'unit {unit} still on old pid {pid}'
    try:
        exe_sha = sha_fn(f'/proc/{pid}/exe')
    except OSError as exc:
        return False, {'active': active, 'pid': pid}, f'exe inspect failed: {type(exc).__name__}'
    if exe_sha != expected_sha256:
        return (
            False,
            {'active': active, 'pid': pid, 'exe_sha256': exe_sha},
            f'unit {unit} exe hash mismatch',
        )
    return True, {'active': active, 'pid': int(pid), 'exe_sha256': exe_sha}, None


def _probe_worker_version_unix():
    code = (
        'import json,socket; '
        f's=socket.socket(socket.AF_UNIX); s.settimeout(5); s.connect({WORKER_SOCKET!r}); '
        's.sendall(json.dumps({"id":"deploy-version","op":"version"}).encode()+b"\\n"); '
        'print(s.makefile("rb").readline().decode())'
    )
    proc = run_cmd('runuser', '-u', 'rast', '--', 'python3', '-I', '-c', code, check=False)
    if proc.returncode != 0:
        err = proc.stderr.strip().splitlines()[-1] if proc.stderr.strip() else f'exit {proc.returncode}'
        return False, {'exit': proc.returncode}, err
    try:
        payload = json.loads(proc.stdout)
    except ValueError as exc:
        return False, {'exit': proc.returncode}, f'invalid JSON: {exc}'
    if payload.get('ok') is not True:
        return False, payload, 'worker op=version returned ok!=true'
    return True, payload, None


def _probe_storage_status_as(user):
    args = [str(LIVE_BIN), 'storage', 'status']
    if user != 'root':
        args = ['runuser', '-u', user, '--', *args]
    proc = run_cmd(*args, check=False)
    line = proc.stdout.strip()
    ready = proc.returncode == 0 and 'storage helper: on' in line
    detail = {'caller': user, 'exit': proc.returncode, 'helper_on': 'storage helper: on' in line, 'line': line}
    err = None if ready else f'caller={user} exit={proc.returncode} line={line!r}'
    return ready, detail, err


def restart_and_verify_worker(
    recorder,
    *,
    expected_sha256,
    timeout_s=15.0,
    interval_s=0.1,
    cmd_runner=run_cmd,
    sha_fn=file_sha256,
    worker_probe_fn=_probe_worker_version_unix,
    clock=time.monotonic,
    sleep=time.sleep,
):
    stage = 'restart-worker'
    old_pid = recorder.run_check(
        'worker_pre_restart_pid',
        stage,
        lambda: {'old_pid': cmd_runner('systemctl', 'show', 'rast-worker.service', '-p', 'MainPID', '--value').stdout.strip()},
    )['old_pid']
    recorder.run_check(
        'worker_systemctl_restart',
        stage,
        lambda: {'restarted': True} if cmd_runner('systemctl', 'restart', 'rast-worker.service') else {},
    )
    pid_ready = recorder.run_check(
        'worker_pid_and_exe_ready',
        stage,
        lambda: wait_until(
            lambda: _probe_unit_pid_hash(
                'rast-worker.service',
                expected_sha256=expected_sha256,
                old_pid=old_pid,
                cmd_runner=cmd_runner,
                sha_fn=sha_fn,
            ),
            timeout_s=timeout_s,
            interval_s=interval_s,
            label='worker process readiness',
            clock=clock,
            sleep=sleep,
        ),
    )
    handshake = recorder.run_check(
        'worker_socket_version_handshake',
        stage,
        lambda: wait_until(
            worker_probe_fn,
            timeout_s=timeout_s,
            interval_s=interval_s,
            label='worker socket op=version',
            clock=clock,
            sleep=sleep,
        ),
    )
    evidence = {
        'stage': stage,
        'old_pid': old_pid,
        'process': pid_ready,
        'handshake': handshake,
    }
    recorder.save_json('worker-restart.json', evidence)
    return evidence


def restart_and_verify_helper(
    recorder,
    *,
    expected_sha256,
    timeout_s=15.0,
    interval_s=0.1,
    cmd_runner=run_cmd,
    sha_fn=file_sha256,
    status_probe_fn=_probe_storage_status_as,
    clock=time.monotonic,
    sleep=time.sleep,
):
    stage = 'restart-storage-helper'
    old_pid = recorder.run_check(
        'helper_pre_restart_pid',
        stage,
        lambda: {'old_pid': cmd_runner('systemctl', 'show', 'rast-storage-helper.service', '-p', 'MainPID', '--value').stdout.strip()},
    )['old_pid']
    recorder.run_check(
        'helper_systemctl_restart',
        stage,
        lambda: {'restarted': True} if cmd_runner('systemctl', 'restart', 'rast-storage-helper.service') else {},
    )
    pid_ready = recorder.run_check(
        'helper_pid_and_exe_ready',
        stage,
        lambda: wait_until(
            lambda: _probe_unit_pid_hash(
                'rast-storage-helper.service',
                expected_sha256=expected_sha256,
                old_pid=old_pid,
                cmd_runner=cmd_runner,
                sha_fn=sha_fn,
            ),
            timeout_s=timeout_s,
            interval_s=interval_s,
            label='storage-helper process readiness',
            clock=clock,
            sleep=sleep,
        ),
    )
    root_ready = recorder.run_check(
        'helper_status_root_ready',
        stage,
        lambda: wait_until(
            lambda: status_probe_fn('root'),
            timeout_s=timeout_s,
            interval_s=interval_s,
            label='storage helper status as root',
            clock=clock,
            sleep=sleep,
        ),
    )
    rast_ready = recorder.run_check(
        'helper_status_rast_ready',
        stage,
        lambda: wait_until(
            lambda: status_probe_fn('rast'),
            timeout_s=timeout_s,
            interval_s=interval_s,
            label='storage helper status as rast',
            clock=clock,
            sleep=sleep,
        ),
    )

    def _check_nobody_rejected():
        ready, detail, _ = status_probe_fn('nobody')
        if ready or detail.get('exit') == 0 or detail.get('helper_on'):
            raise HarnessError(f'nobody was not rejected by storage helper: {detail!r}')
        return detail

    nobody_res = recorder.run_check('helper_status_nobody_rejected', stage, _check_nobody_rejected)
    evidence = {
        'stage': stage,
        'old_pid': old_pid,
        'process': pid_ready,
        'callers': {
            'root': root_ready,
            'rast': rast_ready,
            'nobody': nobody_res,
        },
    }
    recorder.save_json('helper-restart.json', evidence)
    return evidence


def wait_for_healthz(timeout_s=20.0, interval_s=0.25):
    def _probe():
        conn = http.client.HTTPConnection(BASE_HOST, BASE_PORT, timeout=3)
        try:
            conn.request('GET', '/healthz', headers={'Connection': 'close'})
            resp = conn.getresponse()
            body = resp.read()
            if resp.status == 200:
                return True, {'status': resp.status, 'bytes': len(body)}, None
            return False, {'status': resp.status}, f'/healthz HTTP {resp.status}'
        except OSError as exc:
            return False, None, f'{type(exc).__name__}: {exc}'
        finally:
            conn.close()

    return wait_until(_probe, timeout_s=timeout_s, interval_s=interval_s, label='web /healthz')


def read_schema_state():
    conn = sqlite3.connect(f'file:{DB_PATH}?mode=ro', uri=True)
    try:
        version = conn.execute('SELECT max(version) FROM _sqlx_migrations WHERE success=1').fetchone()[0]
        has_shortcuts = bool(
            conn.execute(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='app_shortcuts'"
            ).fetchone()[0]
        )
        quick_check = conn.execute('PRAGMA quick_check').fetchone()[0]
        return {'version': version, 'app_shortcuts': has_shortcuts, 'quick_check': quick_check}
    finally:
        conn.close()


def atomic_replace_binary(src_path):
    staging = LIVE_BIN.with_name(f'rast.deploy-staging.{os.getpid()}')
    if staging.exists():
        staging.unlink()
    shutil.copyfile(src_path, staging)
    os.chown(staging, 0, 0)
    os.chmod(staging, 0o755)
    with open(staging, 'rb') as handle:
        os.fsync(handle.fileno())
    os.replace(staging, LIVE_BIN)
    dir_fd = os.open(str(LIVE_BIN.parent), os.O_DIRECTORY)
    try:
        os.fsync(dir_fd)
    finally:
        os.close(dir_fd)


def sqlite_consistent_backup(dest_path):
    src = sqlite3.connect(f'file:{DB_PATH}?mode=ro', uri=True)
    dst = sqlite3.connect(str(dest_path))
    try:
        src.backup(dst)
    finally:
        dst.close()
        src.close()
    os.chmod(dest_path, 0o600)


def compare_snapshots(
    before, after, *, mode, expected_candidate_sha=None, expected_shortcuts=0, preserve_shortcuts=False,
    allow_phase6_backup_mount=False,
):
    restarted = set(RAST_UNITS)
    checks = {}
    checks['containers'] = before['containers'] == after['containers']
    checks['identities'] = before['identities'] == after['identities']
    checks['host_mountinfo_raw_equal'] = before['mountinfo']['host'] == after['mountinfo']['host']
    checks['unrelated_services_equal'] = all(
        before['services'][k] == v for k, v in after['services'].items() if k not in restarted
    )
    checks['rast_services_active_no_crash'] = all(
        after['services'][u]['ActiveState'] == 'active' and after['services'][u]['NRestarts'] == '0'
        for u in restarted
    )
    checks['enabled_state_preserved'] = all(
        before['services'][k]['UnitFileState'] == v['UnitFileState']
        for k, v in after['services'].items()
    )
    checks['casaos_no_fatal'] = after['casaos_journal']['fatal_count'] == 0
    checks['quiescence'] = after['established_8720'] == 0
    checks['persistent_directory_metadata_equal'] = {
        k: v for k, v in before['directory_metadata'].items() if not k.startswith('/run/')
    } == {
        k: v for k, v in after['directory_metadata'].items() if not k.startswith('/run/')
    }

    rast_uid = _extract_uid_from_id_output(after['identities'].get('rast'))
    web_mount_check = normalize_and_compare_web_mountinfo(
        before['mountinfo']['web'],
        after['mountinfo']['web'],
        host_after_text=after['mountinfo']['host'],
        read_write_paths=tuple(after.get('unit_sandbox', {}).get('ReadWritePathsList', DEFAULT_READ_WRITE_PATHS)),
        unit_sandbox=after.get('unit_sandbox'),
        rast_uid=rast_uid,
        allow_new_readwrite_paths=(str(PHASE6_BACKUP_DIR),) if allow_phase6_backup_mount else (),
    )
    checks['web_mountinfo_normalized_equal'] = web_mount_check['passed']

    if mode == 'rollback':
        checks['migrations'] = before['migrations'] == after['migrations']
        checks['tables'] = before['tables'] == after['tables']
        checks['hashes'] = before['hashes'] == after['hashes']
        expected_live_sha = before['hashes'][str(LIVE_BIN)]
    elif mode == 'deploy':
        checks['migrations'] = (
            expected_deploy_migrations(before['migrations']) == after['migrations']
        )
        b_tables = {k: v for k, v in before['tables'].items() if k != 'app_shortcuts'}
        a_tables = {k: v for k, v in after['tables'].items() if k != 'app_shortcuts'}
        checks['tables_except_shortcuts_equal'] = b_tables == a_tables
        checks['app_shortcuts_count_matches'] = len(after['tables'].get('app_shortcuts', [])) == expected_shortcuts
        if preserve_shortcuts:
            checks['app_shortcuts_preserved'] = (
                before['tables'].get('app_shortcuts', []) == after['tables'].get('app_shortcuts', [])
            )
        b_hashes = {k: v for k, v in before['hashes'].items() if k != str(LIVE_BIN)}
        a_hashes = {k: v for k, v in after['hashes'].items() if k != str(LIVE_BIN)}
        checks['hashes_except_live_rast_equal'] = b_hashes == a_hashes
        checks['live_rast_hash_matches_candidate'] = (
            after['hashes'].get(str(LIVE_BIN)) == expected_candidate_sha
        )
        expected_live_sha = expected_candidate_sha
    else:
        raise ValueError(f'unknown comparison mode: {mode}')

    checks['running_exe_hashes_match'] = all(
        file_sha256(f'/proc/{after["services"][u]["MainPID"]}/exe') == expected_live_sha
        for u in restarted
    )

    return {
        'mode': mode,
        'passed': all(checks.values()),
        'passed_count': sum(checks.values()),
        'total_count': len(checks),
        'checks': checks,
        'web_mount_normalization': web_mount_check,
        'expected_pid_changes': {
            u: [before['services'][u]['MainPID'], after['services'][u]['MainPID']]
            for u in RAST_UNITS
        },
    }


def validate_rollback_backup(evidence_dir, binary_backup_path, before=None):
    """Validate every restore prerequisite before any service can be stopped."""
    edir = pathlib.Path(evidence_dir)
    backup_bin = pathlib.Path(binary_backup_path)
    before = before if before is not None else json.loads((edir / 'before.json').read_text())
    backup_meta = json.loads((edir / 'backup.json').read_text())
    meta = backup_meta.get('db_metadata')
    if not isinstance(meta, dict) or any(
        type(meta.get(key)) is not int or meta[key] < 0 for key in ('uid', 'gid', 'mode')
    ) or meta['mode'] > 0o7777:
        raise HarnessError('rollback requires complete integer db_metadata uid/gid/mode')
    expected_old_sha = before['hashes'][str(LIVE_BIN)]
    db_file = backup_meta.get('db_backup_file', 'rast.db')
    if db_file not in ('rast.db', 'rast.quiesced.db'):
        raise HarnessError('invalid rollback database backup filename')
    if not backup_bin.is_file() or not (edir / db_file).is_file() or not (edir / 'rast.toml').is_file():
        raise HarnessError('rollback prerequisites missing')
    if file_sha256(backup_bin) != expected_old_sha:
        raise HarnessError('binary backup SHA-256 mismatch against baseline')
    for filename, key in ((db_file, 'db_sha256'), ('rast.toml', 'config_sha256')):
        if file_sha256(edir / filename) != backup_meta.get(key):
            raise HarnessError(f'rollback {filename} backup SHA-256 mismatch')
    conn = sqlite3.connect(f'file:{edir / db_file}?mode=ro', uri=True)
    try:
        if conn.execute('PRAGMA quick_check').fetchone()[0] != 'ok':
            raise HarnessError('rollback database quick_check failed')
    finally:
        conn.close()
    return backup_meta


def perform_rollback(evidence_dir, binary_backup_path, reason, recorder=None):
    edir = pathlib.Path(evidence_dir)
    backup_bin = pathlib.Path(binary_backup_path)
    before = json.loads((edir / 'before.json').read_text())
    backup_meta = validate_rollback_backup(edir, backup_bin, before)
    expected_old_sha = before['hashes'][str(LIVE_BIN)]
    rec = recorder or SubcheckRecorder(edir)
    rec.best_effort = True
    preservation_errors = []

    units_stopped = False
    sidecars = {}
    try:
        run_cmd('systemctl', 'stop', *RAST_UNITS)
        units_stopped = True
        for suffix in ('-wal', '-shm'):
            sidecar = pathlib.Path(str(DB_PATH) + suffix)
            if sidecar.exists():
                try:
                    sidecars[sidecar.name] = {
                        'size': sidecar.stat().st_size,
                        'sha256': file_sha256(sidecar),
                    }
                    shutil.copy2(sidecar, edir / f'rollback-{sidecar.name}')
                except OSError as exc:
                    preservation_errors.append({'file': sidecar.name, 'error': type(exc).__name__})
                try:
                    sidecar.unlink()
                except OSError as exc:
                    preservation_errors.append({'file': sidecar.name, 'action': 'unlink', 'error': type(exc).__name__})
        if DB_PATH.exists():
            try:
                shutil.copy2(DB_PATH, edir / 'rollback-forward-rast.db')
            except OSError as exc:
                preservation_errors.append({'file': 'rollback-forward-rast.db', 'error': type(exc).__name__})
        shutil.copy2(edir / backup_meta.get('db_backup_file', 'rast.db'), DB_PATH)
        meta = backup_meta['db_metadata']
        os.chown(DB_PATH, meta['uid'], meta['gid'])
        os.chmod(DB_PATH, meta['mode'])

        atomic_replace_binary(backup_bin)
        if backup_meta.get('profile') == 'phase6':
            restore_phase6_configuration(edir, backup_meta)
            run_cmd('systemctl', 'daemon-reload')
    finally:
        if units_stopped:
            # Revive all units once stopped, even if forward preservation or replacement raised.
            run_cmd('systemctl', 'start', 'rast-worker.service', 'rast-storage-helper.service', 'rast.service')

    health = wait_for_healthz(timeout_s=20.0)
    worker_ok = wait_until(
        lambda: _probe_unit_pid_hash('rast-worker.service', expected_sha256=expected_old_sha),
        timeout_s=15.0,
        label='rollback worker exe readiness',
    )
    worker_hs = wait_until(
        _probe_worker_version_unix, timeout_s=15.0, label='rollback worker socket version'
    )
    helper_ok = wait_until(
        lambda: _probe_unit_pid_hash('rast-storage-helper.service', expected_sha256=expected_old_sha),
        timeout_s=15.0,
        label='rollback helper exe readiness',
    )
    helper_root = wait_until(
        lambda: _probe_storage_status_as('root'), timeout_s=15.0, label='rollback helper root'
    )
    helper_rast = wait_until(
        lambda: _probe_storage_status_as('rast'), timeout_s=15.0, label='rollback helper rast'
    )
    _, nobody_detail, _ = _probe_storage_status_as('nobody')
    if nobody_detail['exit'] == 0 or nobody_detail['helper_on']:
        raise HarnessError('rollback helper did not reject nobody')

    schema = read_schema_state()
    baseline_schema = backup_meta.get('baseline_schema') or {
        'version': before['migrations'][-1]['version'],
        'app_shortcuts': 'app_shortcuts' in before['tables'],
        'quick_check': 'ok',
    }
    if schema != baseline_schema:
        raise HarnessError(f'unexpected schema state after rollback: {schema!r}')
    if file_sha256(CONFIG_PATH) != before['hashes'][str(CONFIG_PATH)]:
        raise HarnessError('config hash mismatch after rollback')

    result = {
        'time': now_iso(),
        'reason': redact_text(reason),
        'health': health,
        'schema': schema,
        'sha256': file_sha256(LIVE_BIN),
        'sidecars': sidecars,
        'preservation_errors': preservation_errors,
        'persistence_errors': list(rec.persistence_errors),
        'worker': {'process': worker_ok, 'handshake': worker_hs},
        'helper': {
            'process': helper_ok,
            'root': helper_root,
            'rast': helper_rast,
            'nobody': nobody_detail,
        },
        'services': {u: run_cmd('systemctl', 'is-active', u).stdout.strip() for u in RAST_UNITS},
    }
    for unit, status in result['services'].items():
        if status != 'active':
            raise HarnessError(f'unit {unit} is not active after rollback: {status}')
    rec.save_json('rollback.json', result)
    return result


def validate_predeploy_schema(schema):
    """Accept both the original 41->42 deployment and a schema-42 redeploy."""
    if schema.get('quick_check') != 'ok' or schema.get('version') not in (41, 42):
        return False
    return schema.get('app_shortcuts') is (schema['version'] == 42)


def validate_deploy_profile_schema(schema, phase6=False, validator_fix=False):
    return validate_predeploy_schema(schema) and (not (phase6 or validator_fix) or schema['version'] == 42)


COEXISTENCE_ENDPOINT = '/api/admin/storage/casaos'


def check_docker_available(http_json, *, endpoint=COEXISTENCE_ENDPOINT):
    """Require the real coexistence endpoint and its top-level boolean field."""
    if endpoint != COEXISTENCE_ENDPOINT:
        raise HarnessError('dockerAvailable must be checked at the CasaOS coexistence endpoint')
    report, _ = http_json('GET', endpoint, expected=200)
    if not isinstance(report, dict) or report.get('dockerAvailable') is not True:
        raise HarnessError('coexistence endpoint did not return top-level dockerAvailable=true')
    return {k: report.get(k) for k in ('dockerAvailable', 'dockerReason', 'detected', 'appdataReadable')}


def check_pre_swap_snapshot(before, current, *, expected_shortcuts=4):
    """Fail closed on missing hashes or drift; never substitute a 'files' field."""
    keys = ('containers', 'services', 'identities', 'tables', 'migrations', 'hashes',
            'directory_metadata', 'unit_sandbox', 'mountinfo')
    missing = [key for key in keys if key not in before or key not in current]
    if missing:
        raise HarnessError('snapshot fields missing: ' + ','.join(missing))
    drift = [key for key in keys if before[key] != current[key]]
    if drift:
        raise HarnessError('pre-swap baseline drift: ' + ','.join(drift))
    if len(current['tables'].get('app_shortcuts', [])) != expected_shortcuts:
        raise HarnessError('unexpected baseline shortcut count')
    if current.get('established_8720') != 0 or current.get('casaos_journal', {}).get('fatal_count') != 0:
        raise HarnessError('pre-swap quiescence/CasaOS journal check failed')
    if len(current['containers']) != 10 or sum(c['state']['Running'] for c in current['containers']) != 7:
        raise HarnessError('expected ten baseline containers, seven running')
    if not all(s['ActiveState'] == 'active' and s['NRestarts'] == '0' for s in current['services'].values()):
        raise HarnessError('baseline services must be active without restarts')
    return {'hashes_read': True, 'unchanged_fields': list(keys), 'shortcuts': expected_shortcuts}


def replay_validator_evidence(evidence_dir):
    """Read saved evidence only: no live HTTP, service commands, or /proc access."""
    edir = pathlib.Path(evidence_dir)
    before = json.loads((edir / 'before.json').read_text())
    current = json.loads((edir / 'pre-swap.json').read_text())
    snapshot = check_pre_swap_snapshot(before, current)
    backup = validate_rollback_backup(edir, edir / 'rast.previous', before)
    calls = []
    def recorded_http(method, path, **kwargs):
        calls.append((method, path))
        return {'dockerAvailable': True}, []
    check_docker_available(recorded_http)
    try:
        check_docker_available(recorded_http, endpoint='/api/bootstrap')
    except HarnessError:
        wrong_endpoint_rejected = True
    else:
        raise HarnessError('wrong endpoint accepted during replay')
    if calls != [('GET', COEXISTENCE_ENDPOINT)]:
        raise HarnessError('unexpected endpoint replay requests')
    return {'offline_replay': 'PASS', 'snapshot': snapshot,
            'db_metadata': backup['db_metadata'], 'backup_checksums_valid': True,
            'correct_endpoint_contract': True, 'wrong_endpoint_rejected': wrong_endpoint_rejected,
            'http_responses_synthetic': True, 'live_operations': 0}


def http_timeout_for_path(path):
    return 300 if path.endswith('/readiness') or path.endswith('/removal-readiness') else 30


def expected_deploy_migrations(migrations):
    if not migrations:
        raise HarnessError('baseline migrations are empty')
    version = migrations[-1].get('version')
    if version == 41:
        return migrations + [{'version': 42, 'success': 1}]
    if version == 42:
        return migrations
    raise HarnessError(f'unsupported baseline migration version: {version!r}')


def _stat_metadata(path):
    st = pathlib.Path(path).lstat()
    if not stat.S_ISREG(st.st_mode):
        raise HarnessError(f'expected regular file: {path}')
    return {
        'uid': st.st_uid,
        'gid': st.st_gid,
        'mode': st.st_mode & 0o7777,
        'mtime_ns': st.st_mtime_ns,
        'atime_ns': st.st_atime_ns,
    }


def capture_phase6_dropins(evidence_dir):
    backup_dir = pathlib.Path(evidence_dir) / 'systemd-dropins'
    backup_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(backup_dir, 0o700)
    entries = []
    for unit, path in PHASE6_DROPIN_PATHS.items():
        parent = path.parent
        parent_state = []
        cursor = parent
        missing = []
        while not cursor.exists():
            missing.append(cursor)
            cursor = cursor.parent
        for missing_dir in reversed(missing):
            parent_state.append({'path': str(missing_dir), 'existed': False})
        if path.is_symlink():
            raise HarnessError(f'unsupported symlink drop-in: {path}')
        exists = path.exists()
        item = {
            'unit': unit,
            'path': str(path),
            'exists': exists,
            'metadata': _stat_metadata(path) if exists else None,
            'created_directories': parent_state,
            'backup_copy': None,
        }
        if exists:
            backup_copy = backup_dir / f'{unit}.phase6-backup.conf.original'
            shutil.copy2(path, backup_copy)
            os.chown(backup_copy, 0, 0)
            os.chmod(backup_copy, 0o600)
            item['backup_copy'] = str(backup_copy)
        entries.append(item)
    return entries


def prepare_phase6_backup_dir():
    backup_dir = PHASE6_BACKUP_DIR
    if backup_dir.is_symlink() or backup_dir.parent.is_symlink():
        raise HarnessError(f'Phase 6 backup directory must not be a symlink: {backup_dir}')
    backup_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    if not backup_dir.is_dir():
        raise HarnessError(f'Phase 6 backup path is not a directory: {backup_dir}')
    try:
        rast = pwd.getpwnam('rast')
        data_dev = pathlib.Path('/DATA').stat().st_dev
    except (KeyError, OSError) as exc:
        raise HarnessError(f'cannot validate Phase 6 backup ownership or /DATA device: {exc}') from exc
    if backup_dir.stat().st_dev == data_dev:
        raise HarnessError('Phase 6 backup directory must be on a different device from /DATA')
    os.chown(backup_dir, rast.pw_uid, rast.pw_gid)
    os.chmod(backup_dir, 0o700)
    st = backup_dir.stat()
    if st.st_uid != rast.pw_uid or st.st_gid != rast.pw_gid or stat.S_IMODE(st.st_mode) != 0o700:
        raise HarnessError('Phase 6 backup directory owner/mode verification failed')
    return {'path': str(backup_dir), 'uid': st.st_uid, 'gid': st.st_gid, 'mode': st.st_mode & 0o7777, 'dev': st.st_dev}


def apply_phase6_dropins():
    backup_csv = ','.join(PHASE6_DATA_EXCLUDES)
    for unit, path in PHASE6_DROPIN_PATHS.items():
        path.parent.mkdir(mode=0o755, parents=True, exist_ok=True)
        lines = [
            '[Service]',
            f'Environment=RAST_BACKUP_DIR={PHASE6_BACKUP_DIR}',
            f'Environment=RAST_BACKUP_DATA_EXCLUDES={backup_csv}',
        ]
        if unit == 'rast-storage-helper.service':
            lines.append(f'Environment=RAST_RECOVERY_EVIDENCE_DIR={PHASE6_RECOVERY_EVIDENCE_DIR}')
        lines.append(f'ReadWritePaths={PHASE6_BACKUP_DIR}')
        path.write_text('\n'.join(lines) + '\n')
        os.chmod(path, 0o644)
        os.chown(path, 0, 0)


def restore_phase6_configuration(evidence_dir, backup_meta):
    phase6 = backup_meta.get('phase6') or {}
    config_metadata = phase6.get('config_metadata')
    if config_metadata:
        config_backup = pathlib.Path(evidence_dir) / 'rast.toml'
        shutil.copy2(config_backup, CONFIG_PATH)
        os.chown(CONFIG_PATH, config_metadata['uid'], config_metadata['gid'])
        os.chmod(CONFIG_PATH, config_metadata['mode'])
        os.utime(
            CONFIG_PATH,
            ns=(config_metadata['atime_ns'], config_metadata['mtime_ns']),
        )

    for item in phase6.get('dropins', []):
        path = pathlib.Path(item['path'])
        if path.exists() or path.is_symlink():
            path.unlink()
        if item['exists']:
            source = pathlib.Path(item['backup_copy'])
            path.parent.mkdir(mode=0o755, parents=True, exist_ok=True)
            shutil.copy2(source, path)
            metadata = item['metadata']
            os.chown(path, metadata['uid'], metadata['gid'])
            os.chmod(path, metadata['mode'])
            os.utime(path, ns=(metadata['atime_ns'], metadata['mtime_ns']))
        for directory in reversed(item.get('created_directories', [])):
            if not directory['existed']:
                try:
                    pathlib.Path(directory['path']).rmdir()
                except OSError:
                    pass


def _phase6_from_backup(evidence_dir):
    backup_path = pathlib.Path(evidence_dir) / 'backup.json'
    if not backup_path.exists():
        return False
    return json.loads(backup_path.read_text()).get('profile') == 'phase6'


def _safe_readiness_summary(payload):
    gates = payload.get('gates') if isinstance(payload, dict) else None
    if not isinstance(gates, list):
        raise HarnessError('removal-readiness response omitted gates')
    wanted = ('backup-verified', 'rollback-available')
    summary = []
    for gate_id in wanted:
        matches = [g for g in gates if isinstance(g, dict) and g.get('id') == gate_id]
        if len(matches) != 1:
            raise HarnessError(f'removal-readiness response has invalid {gate_id} gate count')
        summary.append({'id': gate_id, 'satisfied': matches[0].get('satisfied') is True})
    return {'ready': payload.get('ready') is True, 'gates': summary}


def run_removal_readiness_check(http_json, recorder):
    payload, _ = http_json('GET', '/api/admin/storage/casaos/removal-readiness', expected=200)
    summary = _safe_readiness_summary(payload)
    recorder.save_json('removal-readiness.json', summary)
    if any(gate['satisfied'] is not True for gate in summary['gates']):
        raise HarnessError('removal-readiness recovery gates are not satisfied')
    return summary


def handle_verification_failure(evidence_dir, binary_backup_path, stage, failed_name, exc, recorder, rollback_fn=None):
    recorder.best_effort = True
    try:
        recorder.write_failure(stage, failed_name, exc)
    finally:
        rollback = rollback_fn or perform_rollback
        rollback(evidence_dir, binary_backup_path, f'verification gate failed at {stage}/{failed_name}', recorder)


def deploy_binary(evidence_dir, candidate_path, binary_backup_path, expected_head=None, *, phase6=False,
                  validator_fix=False, source_dir='/mnt/hdd2_HDD-1/Project/active/RAST',
                  transaction_state=None):
    if phase6 and validator_fix:
        raise HarnessError('phase6 and validator-fix profiles are mutually exclusive')
    edir = pathlib.Path(evidence_dir)
    recorder = SubcheckRecorder(edir)
    backup_bin = pathlib.Path(binary_backup_path)
    candidate = pathlib.Path(candidate_path)
    before = json.loads((edir / 'before.json').read_text())
    state = transaction_state if transaction_state is not None else {}
    state.update(swap_started=False, rollback_completed=False)
    swap_started = False

    def _preflight():
        established = run_cmd(
            'ss', '-Htn', 'state', 'established', f'( sport = :{BASE_PORT} )'
        ).stdout.splitlines()
        if established:
            raise HarnessError(f'QUIESCENCE FAILED: {len(established)} established connections')
        if expected_head:
            head = run_cmd('git', '-C', str(source_dir), 'rev-parse', 'HEAD').stdout.strip()
            if head != expected_head:
                raise HarnessError(f'HEAD mismatch: got {head}, expected {expected_head}')
            run_cmd('git', '-C', str(source_dir), 'diff', '--exit-code', expected_head, '--', '.', ':!docs')
        if validator_fix:
            check_pre_swap_snapshot(before, capture_snapshot(edir / 'pre-swap.json'))
            if not expected_head:
                raise HarnessError('validator-fix requires an exact source commit')
            if file_sha256(candidate) == file_sha256(LIVE_BIN):
                raise HarnessError('candidate is already the live binary')
        live_sha = file_sha256(LIVE_BIN)
        if live_sha != before['hashes'][str(LIVE_BIN)]:
            raise HarnessError('live binary changed since baseline snapshot')
        if backup_bin.exists() or (edir / 'rast.db').exists():
            raise HarnessError('backup destination already exists')
        schema = read_schema_state()
        if not validate_deploy_profile_schema(schema, phase6=phase6, validator_fix=validator_fix):
            raise HarnessError(f'unexpected pre-deploy schema state: {schema!r}')
        return {'live_sha256': live_sha, 'schema': schema}

    try:
        preflight = recorder.run_check('deploy_preflight', 'deploy', _preflight)

        def _backup():
            config_metadata = _stat_metadata(CONFIG_PATH) if phase6 else None
            shutil.copy2(LIVE_BIN, backup_bin)
            shutil.copy2(CONFIG_PATH, edir / 'rast.toml')
            os.chmod(edir / 'rast.toml', 0o600)
            st = DB_PATH.stat()
            sqlite_consistent_backup(edir / 'rast.db')
            meta = {
                'time': now_iso(),
                'binary_backup': str(backup_bin),
                'binary_sha256': file_sha256(backup_bin),
                'config_sha256': file_sha256(edir / 'rast.toml'),
                'db_sha256': file_sha256(edir / 'rast.db'),
                'db_metadata': {'uid': st.st_uid, 'gid': st.st_gid, 'mode': st.st_mode & 0o7777},
                'sqlite_backup_api': True,
                'candidate_sha256': file_sha256(candidate),
                'candidate_bytes': candidate.stat().st_size,
            }
            if meta['binary_sha256'] != before['hashes'][str(LIVE_BIN)]:
                raise HarnessError('binary backup verification failed')
            meta['baseline_schema'] = preflight['schema']
            meta['profile'] = 'phase6' if phase6 else ('validator-fix' if validator_fix else 'default')
            meta['source_commit'] = expected_head
            meta['source_dir'] = str(source_dir)
            if phase6:
                meta['phase6'] = {
                    'config_metadata': _stat_metadata(CONFIG_PATH),
                    'dropins': capture_phase6_dropins(edir),
                }
            recorder.save_json('backup.json', meta)
            validate_rollback_backup(edir, backup_bin, before)
            return meta

        backup_meta = recorder.run_check('backup_binary_db_config', 'deploy', _backup)
        if phase6:
            def _configure_phase6():
                directory = prepare_phase6_backup_dir()
                apply_phase6_dropins()
                run_cmd('systemctl', 'daemon-reload')
                return {'backup_directory': directory, 'dropins': list(PHASE6_DROPIN_PATHS)}
            recorder.run_check('phase6_backup_configuration', 'deploy', _configure_phase6)

        def _quiescent_swap():
            nonlocal swap_started
            validate_rollback_backup(edir, backup_bin, before)
            established = run_cmd(
                'ss', '-Htn', 'state', 'established', f'( sport = :{BASE_PORT} )'
            ).stdout.splitlines()
            if established:
                raise HarnessError('QUIESCENCE FAILED right before service stop')
            stop_begin = now_iso()
            swap_started = True
            state['swap_started'] = True
            run_cmd('systemctl', 'stop', 'rast.service')
            # Keep the initial validated backup immutable until the new manifest
            # has atomically selected a separate, complete quiesced backup.
            sqlite_consistent_backup(edir / 'rast.quiesced.db')
            backup_meta['db_backup_file'] = 'rast.quiesced.db'
            backup_meta['db_sha256'] = file_sha256(edir / 'rast.quiesced.db')
            backup_meta['final_db_snapshot_web_stopped'] = True
            recorder.save_json('backup.json', backup_meta)
            validate_rollback_backup(edir, backup_bin, before)
            atomic_replace_binary(candidate)
            run_cmd('systemctl', 'start', 'rast.service')
            health = wait_for_healthz(timeout_s=20.0)
            pid_ready = wait_until(
                lambda: _probe_unit_pid_hash(
                    'rast.service',
                    expected_sha256=backup_meta['candidate_sha256'],
                    old_pid=before['services']['rast.service']['MainPID'],
                ),
                timeout_s=15.0,
                label='web process readiness',
            )
            schema = read_schema_state()
            if schema != {'version': 42, 'app_shortcuts': True, 'quick_check': 'ok'}:
                raise HarnessError(f'post-deploy schema mismatch: {schema!r}')
            result = {
                'stop_start_begin': stop_begin,
                'verified_at': now_iso(),
                'main_pid': pid_ready['detail']['pid'],
                'health': health,
                'schema': schema,
                'sha256': file_sha256(LIVE_BIN),
                'candidate_bytes': LIVE_BIN.stat().st_size,
            }
            recorder.save_json('deployment.json', result)
            return result

        return recorder.run_check('swap_binary_and_start_web', 'deploy', _quiescent_swap)
    except BaseException as exc:
        failed_name = recorder.entries[-1]['name'] if recorder.entries else 'deploy_init'
        recorder.best_effort = True
        try:
            recorder.write_failure('deploy', failed_name, exc)
        finally:
            if (swap_started or phase6) and backup_bin.exists() and (edir / 'rast.db').exists() and (edir / 'backup.json').exists():
                perform_rollback(edir, backup_bin, f'deploy gate failed at {failed_name}', recorder)
                state['rollback_completed'] = True
        raise


def verify_live(evidence_dir, binary_backup_path, *, creds=None, credential_reader=None, transaction_state=None):
    if creds is None:
        if credential_reader is None:
            raise HarnessError('verify_live requires creds or credential_reader')
        creds = dict(credential_reader())
    else:
        creds = dict(creds)
    edir = pathlib.Path(evidence_dir)
    recorder = SubcheckRecorder(edir)
    if creds.get('password'):
        recorder.add_secret(creds['password'])
    before = json.loads((edir / 'before.json').read_text())
    deployment = json.loads((edir / 'deployment.json').read_text())
    candidate_sha = deployment['sha256']
    phase6 = _phase6_from_backup(edir)
    validator_fix = json.loads((edir / 'backup.json').read_text()).get('profile') == 'validator-fix'
    preserve_shortcuts = phase6 or validator_fix
    expected_shortcuts = 4 if validator_fix else 2
    requests_log = []
    session_cookie = None
    csrf_token = None
    stage = 'login'

    def http_json(method, path, body=None, expected=200):
        headers = {'Connection': 'close', 'Origin': f'http://{BASE_HOST}:{BASE_PORT}'}
        if session_cookie:
            headers['Cookie'] = session_cookie
        if csrf_token:
            headers['X-CSRF-Token'] = csrf_token
        if body is not None:
            headers['Content-Type'] = 'application/json'
        timeout = http_timeout_for_path(path)
        conn = http.client.HTTPConnection(BASE_HOST, BASE_PORT, timeout=timeout)
        try:
            conn.request(method, path, body=json.dumps(body) if body is not None else None, headers=headers)
            resp = conn.getresponse()
            raw = resp.read(8 * 1024 * 1024)
            status = resp.status
            cookies = resp.headers.get_all('Set-Cookie') or []
            new_cookie = next(
                (v.split(';', 1)[0] for v in cookies if v.startswith('rast_session=')),
                None,
            )
            entry = {
                'method': method,
                'path': path,
                'status': status,
                'bytes': len(raw),
                'time': now_iso(),
            }
            if status >= 400:
                entry['error_summary'] = error_summary(raw)
            requests_log.append(entry)
            recorder.save_json('http-summary.json', requests_log)
            if status != expected:
                raise HarnessError(f'{method} {path}: expected HTTP {expected}, got {status}')
            return json.loads(raw), new_cookie
        finally:
            conn.close()

    try:
        def _login():
            nonlocal session_cookie, csrf_token
            data, new_cookie = http_json('POST', '/api/auth/login', creds, expected=200)
            creds.clear()
            csrf_token = data.get('csrfToken')
            session_cookie = new_cookie
            if csrf_token:
                recorder.add_secret(csrf_token)
            if session_cookie:
                recorder.add_secret(session_cookie)
            if not session_cookie or not csrf_token:
                raise HarnessError('fresh login returned 200 without session cookie or csrfToken')
            return {'login_status': 200, 'cookie_present': True, 'csrf_present': True}

        recorder.run_check('fresh_login', stage, _login)

        stage = 'initial-coexistence'
        def _coexistence_initial():
            summary = check_docker_available(http_json)
            recorder.save_json('coexistence-initial.json', summary)
            return summary

        recorder.run_check('coexistence_before_restarts', stage, _coexistence_initial)

        stage = 'restart-worker'
        restart_and_verify_worker(recorder, expected_sha256=candidate_sha)

        stage = 'restart-storage-helper'
        restart_and_verify_helper(recorder, expected_sha256=candidate_sha)

        stage = 'post-restart-coexistence'
        def _coexistence_after():
            summary = check_docker_available(http_json)
            recorder.save_json('coexistence-after-restarts.json', summary)
            return summary

        recorder.run_check('coexistence_after_restarts', stage, _coexistence_after)
        if phase6:
            stage = 'removal-readiness'
            recorder.run_check(
                'phase6_removal_readiness', stage,
                lambda: run_removal_readiness_check(http_json, recorder),
            )

        stage = 'h5-live'
        h5_results = {}
        for app, expected_status in H5_EXPECTATIONS:
            def _check_app(app_name=app, want=expected_status):
                payload, _ = http_json('GET', f'/api/admin/storage/casaos/apps/{app_name}', expected=want)
                if want == 200:
                    if payload.get('mappingError') or payload.get('app') != app_name:
                        raise HarnessError(f'unexpected mapping payload for {app_name}')
                    svcs = payload.get('services') or []
                    if not svcs:
                        raise HarnessError(f'{app_name} returned empty services list')
                    info = {
                        'http_status': want,
                        'service_count': len(svcs),
                        'compose_path': payload.get('composePath'),
                    }
                else:
                    info = {'http_status': want, 'rejected_as_expected': True}
                h5_results[app_name] = info
                return info

            recorder.run_check(f'h5_app_{app}', stage, _check_app)
        recorder.save_json('h5-live-results.json', h5_results)

        stage = 'shortcut-port-discovery'
        def _discover_targets():
            inspected = json.loads(run_cmd('docker', 'inspect', 'alist', 'dockhand').stdout)
            targets = []
            evidence = []
            for c in inspected:
                if c['State']['Running'] is not True:
                    raise HarnessError(f'container {c["Name"]} is not running')
                bindings = c['NetworkSettings']['Ports'] or {}
                ports = sorted({
                    b['HostPort']
                    for bs in bindings.values()
                    if bs
                    for b in bs
                    if b['HostIp'] in {'0.0.0.0', BASE_HOST}
                })
                if len(ports) != 1:
                    raise HarnessError(f'ambiguous or missing port for {c["Name"]}: {ports!r}')
                cname = c['Name'].lstrip('/')
                targets.append({
                    'name': 'Alist' if cname == 'alist' else 'Dockhand',
                    'url': f'http://{BASE_HOST}:{ports[0]}/',
                    'containerRef': cname,
                    'iconUrl': '',
                })
                evidence.append({'container': c['Name'], 'id': c['Id'], 'ports': bindings})
            recorder.save_json('shortcut-port-evidence.json', evidence)
            return targets

        targets = [] if validator_fix else recorder.run_check('discover_container_ports', stage, _discover_targets)

        for item in targets:
            stage = f'shortcut-url-{item["containerRef"]}'
            def _probe_url(target=item):
                parsed = urlsplit(target['url'])
                conn = http.client.HTTPConnection(parsed.hostname, parsed.port, timeout=20)
                try:
                    conn.request('GET', parsed.path or '/', headers={'Connection': 'close'})
                    resp = conn.getresponse()
                    body = resp.read(2 * 1024 * 1024)
                    summary = {
                        'url': target['url'],
                        'status': resp.status,
                        'bytes': len(body),
                        'content_type': resp.headers.get('Content-Type'),
                        'html': b'<html' in body.lower() or b'<!doctype html' in body.lower(),
                    }
                finally:
                    conn.close()
                recorder.save_json(f'url-{target["containerRef"]}.json', summary)
                if resp.status != 200 or not summary['html']:
                    raise HarnessError(f'{target["url"]} returned status={resp.status} html={summary["html"]}')
                return summary

            recorder.run_check(f'probe_url_{item["containerRef"]}', stage, _probe_url)

        stage = 'shortcut-preservation' if preserve_shortcuts else 'shortcut-register'
        def _register_shortcuts():
            if preserve_shortcuts:
                listing, _ = http_json('GET', '/api/admin/app-shortcuts', expected=200)
                baseline = before['tables'].get('app_shortcuts', [])
                items = listing.get('items', [])
                if len(baseline) != expected_shortcuts or len(items) != expected_shortcuts:
                    raise HarnessError(f'requires exactly the existing {expected_shortcuts} shortcuts')
                baseline_ids = {row['id'] for row in baseline}
                if {row.get('id') for row in items} != baseline_ids:
                    raise HarnessError('preserved shortcut identities changed')
                recorder.save_json('shortcuts.json', listing)
                return {'count': expected_shortcuts, 'urls': [row.get('url') for row in items]}
            existing, _ = http_json('GET', '/api/admin/app-shortcuts', expected=200)
            if existing.get('items') != []:
                raise HarnessError(f'expected empty shortcuts before registration, got {len(existing.get("items", []))}')
            created = []
            for item in targets:
                resp, _ = http_json('POST', '/api/admin/app-shortcuts', body=item, expected=200)
                if not resp.get('id'):
                    raise HarnessError(f'POST app-shortcuts missing id for {item["containerRef"]}')
                created.append({'id': resp['id'], **item})
            listing, _ = http_json('GET', '/api/admin/app-shortcuts', expected=200)
            items = listing.get('items', [])
            if len(items) != len(created):
                raise HarnessError(f'expected {len(created)} shortcuts, got {len(items)}')
            for want in created:
                if not any(
                    row.get('id') == want['id']
                    and row.get('url') == want['url']
                    and row.get('containerRef') == want['containerRef']
                    for row in items
                ):
                    raise HarnessError(f'registered shortcut {want["containerRef"]} missing from GET list')
            recorder.save_json('shortcuts.json', listing)
            return {'count': len(items), 'urls': [i['url'] for i in created]}

        shortcut_summary = recorder.run_check(
            'preserve_existing_shortcuts' if preserve_shortcuts else 'register_and_list_shortcuts',
            stage,
            _register_shortcuts,
        )

        session_cookie = None
        csrf_token = None

        stage = 'h6-baseline-compare'
        def _final_h6():
            after_snap = capture_snapshot(edir / 'after.json')
            comp = compare_snapshots(
                before,
                after_snap,
                mode='deploy',
                expected_candidate_sha=candidate_sha,
                expected_shortcuts=expected_shortcuts if preserve_shortcuts else len(targets),
                preserve_shortcuts=preserve_shortcuts,
                allow_phase6_backup_mount=phase6,
            )
            recorder.save_json('h6-comparison.json', comp)
            if not comp['passed']:
                raise HarnessError(
                    f'H6 comparison failed ({comp["passed_count"]}/{comp["total_count"]}): '
                    f'{[k for k, v in comp["checks"].items() if not v]!r}'
                )
            return comp

        h6 = recorder.run_check('h6_full_preservation_check', stage, _final_h6)
        result = {
            'result': 'PASS',
            'time': now_iso(),
            'h5': h5_results,
            'shortcuts': shortcut_summary['urls'],
            'h6_passed': f'{h6["passed_count"]}/{h6["total_count"]}',
        }
        recorder.save_json('live-verification.json', result)
        return result
    except BaseException as exc:
        creds.clear()
        session_cookie = None
        csrf_token = None
        failed_name = recorder.entries[-1]['name'] if recorder.entries else stage
        try:
            handle_verification_failure(edir, binary_backup_path, stage, failed_name, exc, recorder)
            if transaction_state is not None:
                transaction_state['rollback_completed'] = True
        except BaseException as rb_exc:
            if transaction_state is not None:
                transaction_state['rollback_error'] = str(rb_exc)
            raise
        raise


def run_dry_run(before_json=None, after_json=None):
    with tempfile.TemporaryDirectory(prefix='rast-deploy-dryrun-') as tmp:
        tmp_path = pathlib.Path(tmp)
        recorder = SubcheckRecorder(tmp_path)
        clock_state = {'t': 100.0}

        def fake_clock():
            return clock_state['t']

        def fake_sleep(dt):
            clock_state['t'] += dt

        worker_calls = {'n': 0}
        def fake_worker_probe():
            worker_calls['n'] += 1
            if worker_calls['n'] < 3:
                return False, {'attempt': worker_calls['n']}, 'ConnectionRefusedError'
            return True, {'id': 'dry-run', 'ok': True}, None

        helper_calls = {'root': 0, 'rast': 0}
        def fake_helper_probe(user):
            if user == 'nobody':
                return False, {'caller': 'nobody', 'exit': 3, 'helper_on': False}, 'exit 3'
            helper_calls[user] += 1
            if helper_calls[user] < 2:
                return False, {'caller': user, 'exit': 3, 'helper_on': False}, 'exit 3'
            return True, {'caller': user, 'exit': 0, 'helper_on': True}, None

        restarted = {'rast-worker.service': False, 'rast-storage-helper.service': False}

        def fake_cmd(*args, check=True, **kwargs):
            if args[:2] == ('systemctl', 'show') and 'MainPID' in args:
                unit = args[2]
                pid = '200' if restarted.get(unit) else '100'
                return subprocess.CompletedProcess(args, 0, pid + '\n', '')
            if args[:2] == ('systemctl', 'is-active'):
                return subprocess.CompletedProcess(args, 0, 'active\n', '')
            if args[:2] == ('systemctl', 'restart'):
                restarted[args[2]] = True
                return subprocess.CompletedProcess(args, 0, '', '')
            raise AssertionError(f'unexpected cmd in dry-run: {args!r}')

        worker_res = restart_and_verify_worker(
            recorder,
            expected_sha256='abc123',
            timeout_s=2.0,
            interval_s=0.05,
            cmd_runner=fake_cmd,
            sha_fn=lambda _p: 'abc123',
            worker_probe_fn=fake_worker_probe,
            clock=fake_clock,
            sleep=fake_sleep,
        )
        helper_res = restart_and_verify_helper(
            recorder,
            expected_sha256='abc123',
            timeout_s=2.0,
            interval_s=0.05,
            cmd_runner=fake_cmd,
            sha_fn=lambda _p: 'abc123',
            status_probe_fn=fake_helper_probe,
            clock=fake_clock,
            sleep=fake_sleep,
        )

        mount_res = None
        if before_json and after_json:
            before = json.loads(pathlib.Path(before_json).read_text())
            after = json.loads(pathlib.Path(after_json).read_text())
            rast_uid = _extract_uid_from_id_output(after['identities'].get('rast'))
            mount_res = normalize_and_compare_web_mountinfo(
                before['mountinfo']['web'],
                after['mountinfo']['web'],
                host_after_text=after['mountinfo']['host'],
                read_write_paths=tuple(after.get('unit_sandbox', {}).get('ReadWritePathsList', DEFAULT_READ_WRITE_PATHS)),
                unit_sandbox=after.get('unit_sandbox') or {'ProtectSystem': 'strict', 'ProtectHome': 'yes', 'PrivateTmp': 'yes', 'PrivateDevices': 'yes'},
                rast_uid=rast_uid,
            )
        else:
            b_txt = (
                '419 1 8:2 / / rw,relatime shared:10 master:1 - ext4 /dev/sda2 rw\n'
                '428 425 0:29 /systemd/inaccessible/dir /run/user ro,nosuid,nodev,noexec shared:20 master:5 - tmpfs tmpfs rw\n'
                '265 425 0:67 / /run/user/112 rw,nosuid,nodev,relatime shared:30 master:209 - tmpfs tmpfs rw,uid=112,gid=113\n'
                '943 419 8:17 / /mnt/hdd2_HDD-1 rw,noatime shared:40 master:765 - ext4 /dev/sdb1 rw\n'
                '903 419 8:2 /var/lib/rast /var/lib/rast rw,nosuid,relatime shared:50 master:1 - ext4 /dev/sda2 rw\n'
            )
            a_txt = (
                '1752 1 8:2 / / rw,relatime shared:90 master:1 - ext4 /dev/sda2 rw\n'
                '1760 1759 0:29 /systemd/inaccessible/dir /run/user ro,nosuid,nodev,noexec shared:91 master:5 - tmpfs tmpfs rw\n'
                '1800 1752 8:17 / /mnt/hdd2_HDD-1 ro,nosuid,noatime shared:92 master:765 - ext4 /dev/sdb1 rw\n'
                '1931 1752 8:2 /var/lib/rast /var/lib/rast rw,nosuid,relatime shared:93 master:1 - ext4 /dev/sda2 rw\n'
            )
            h_txt = (
                '125 33 0:67 / /run/user/112 rw,nosuid,nodev,relatime shared:209 - tmpfs tmpfs rw,uid=112,gid=113\n'
            )
            mount_res = normalize_and_compare_web_mountinfo(
                b_txt,
                a_txt,
                host_after_text=h_txt,
                read_write_paths=('/var/lib/rast', '/srv/rast'),
                unit_sandbox={'ProtectSystem': 'strict', 'ProtectHome': 'yes', 'PrivateTmp': 'yes', 'PrivateDevices': 'yes'},
                rast_uid=996,
            )

        assert (tmp_path / 'subchecks.json').exists()
        assert (tmp_path / 'worker-restart.json').exists()
        assert (tmp_path / 'helper-restart.json').exists()
        assert mount_res['passed'] is True
        return {
            'dry_run': 'PASS',
            'worker_attempts': worker_res['handshake']['attempts'],
            'helper_root_attempts': helper_res['callers']['root']['attempts'],
            'subchecks_recorded': len(recorder.entries),
            'mountinfo_normalized_passed': mount_res['passed'],
            'allowed_artifacts_count': mount_res['allowed_artifacts_count'],
        }


def main(argv=None):
    parser = argparse.ArgumentParser(description='RAST live deploy and verification harness')
    sub = parser.add_subparsers(dest='cmd', required=True)

    p_snap = sub.add_parser('snapshot')
    p_snap.add_argument('out_path')

    p_dep = sub.add_parser('deploy')
    p_dep.add_argument('--evidence-dir', required=True)
    p_dep.add_argument('--candidate', required=True)
    p_dep.add_argument('--binary-backup', required=True)
    p_dep.add_argument('--expected-head')
    p_dep.add_argument('--phase6', action='store_true', help='schema-42 redeploy with verified recovery gates')
    p_dep.add_argument('--validator-fix', action='store_true', help='schema-42 redeploy preserving four shortcuts')
    p_dep.add_argument('--source-dir', default='/mnt/hdd2_HDD-1/Project/active/RAST')

    p_ver = sub.add_parser('verify')
    p_ver.add_argument('--evidence-dir', required=True)
    p_ver.add_argument('--binary-backup', required=True)

    p_rb = sub.add_parser('rollback')
    p_rb.add_argument('--evidence-dir', required=True)
    p_rb.add_argument('--binary-backup', required=True)
    p_rb.add_argument('--reason', required=True)

    p_dry = sub.add_parser('dry-run')
    p_dry.add_argument('--before-json')
    p_dry.add_argument('--after-json')

    args = parser.parse_args(argv)
    os.umask(0o077)
    if args.cmd == 'snapshot':
        snap = capture_snapshot(args.out_path)
        print(json.dumps({
            'snapshot': args.out_path,
            'time': snap['time'],
            'schema': snap['migrations'][-1]['version'],
            'containers': len(snap['containers']),
            'running': sum(c['state']['Running'] for c in snap['containers']),
            'rast_sha256': snap['hashes'][str(LIVE_BIN)],
            'quiescence': snap['established_8720'] == 0,
            'casaos_fatal': snap['casaos_journal']['fatal_count'],
        }, indent=2))
    elif args.cmd == 'deploy':
        res = deploy_binary(
            args.evidence_dir, args.candidate, args.binary_backup, args.expected_head,
            phase6=args.phase6, validator_fix=args.validator_fix, source_dir=args.source_dir,
        )
        print(json.dumps(res, indent=2))
    elif args.cmd == 'verify':
        creds = json.loads(sys.stdin.readline())
        res = verify_live(args.evidence_dir, args.binary_backup, creds=creds)
        print(json.dumps(res, indent=2))
    elif args.cmd == 'rollback':
        res = perform_rollback(args.evidence_dir, args.binary_backup, args.reason)
        print(json.dumps(res, indent=2))
    elif args.cmd == 'dry-run':
        res = run_dry_run(args.before_json, args.after_json)
        print(json.dumps(res, indent=2))


if __name__ == '__main__':
    main()
