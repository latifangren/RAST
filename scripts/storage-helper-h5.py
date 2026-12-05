#!/usr/bin/env python3
"""H5/H6 operator harness. Password and fresh session live only in memory.

Call run(password, controller), where controller supplies the reviewed live
baseline/check/rollback functions. Never pass credentials through CLI arguments.
HTTP evidence is saved BEFORE evaluating a gate, including failed login/GET.
Error bodies are projected onto fixed diagnostic phrases, never persisted raw.
"""
import http.client
import json
import pathlib
import re
import urllib.parse

APPS = ('alist', '9router-go', 'anaconda3', 'big-bear-dockhand', 'blinko',
        'gopeed', 'multica', 'obsidian', 'prowlarr')
COMPOSE_NAMES = ('docker-compose.yml', 'docker-compose.yaml', 'compose.yml', 'compose.yaml')
MAX_BODY = 1024 * 1024
# Only literal phrases from this list can leave a response body. No free text,
# headers, paths, environment values, arbitrary error codes, or body snippets.
DIAGNOSTICS = (
    'permission denied', 'no such file or directory', 'connection refused',
    'connection reset', 'timed out', 'cannot connect to the storage helper',
    'storage helper is not installed', 'unauthorized', 'forbidden',
    'invalid credentials', 'account is locked', 'too many requests',
    'not found', 'unavailable', 'invalid json', 'unknown field',
    'failed to parse', 'cannot read', 'cannot open', 'bad request',
    'internal server error', 'unsupported', 'missing', 'invalid',
)


def error_summary(raw):
    """Conservative projection: even unknown/plain-text bodies cannot leak data."""
    try:
        value = json.loads(raw)
    except (ValueError, UnicodeError):
        return {'format': 'non-json', 'diagnostics': [],
                'detail': 'unstructured response omitted for secrecy'}
    texts = []
    if isinstance(value, dict):
        for key in ('error', 'message', 'detail', 'reason'):
            item = value.get(key)
            if isinstance(item, str):
                texts.append(item.lower())
            elif isinstance(item, dict):
                texts.extend(item[k].lower() for k in ('message', 'detail', 'reason')
                             if isinstance(item.get(k), str))
    text = '\n'.join(texts)
    matches = [phrase for phrase in DIAGNOSTICS if phrase in text]
    return {'format': 'json', 'diagnostics': matches,
            'detail': 'allowlisted error phrases only' if matches else
                      'no recognized safe diagnostic; free text omitted'}


def request(conn, method, path, save, now, evidence, *, body=None, headers=None):
    """No redirect following. Persist metadata before returning to gate code."""
    url = f'http://{conn.host}:{conn.port}{path}'
    status = None
    try:
        conn.request(method, path, body=body, headers=headers or {})
        response = conn.getresponse()
        status = response.status
        cookie = None
        if path == '/api/auth/login' and status == 200:
            cookie = next((v.split(';', 1)[0] for v in
                           response.headers.get_all('Set-Cookie', [])
                           if v.startswith('rast_session=')), None)
        raw = response.read(MAX_BODY + 1)
        record = {'timestamp': now(), 'method': method, 'url': url,
                  'http_status': status, 'body_omitted': True}
        if status != 200:
            record['error_summary'] = error_summary(raw[:MAX_BODY])
        elif len(raw) > MAX_BODY:
            record['error_summary'] = {'detail': 'response exceeds size limit'}
        save(evidence, record)
        if status != 200:
            raise RuntimeError(f'{method} {path}: HTTP {status}; see {evidence}')
        if len(raw) > MAX_BODY:
            raise RuntimeError(f'{method} {path}: response exceeds size limit')
        return raw, cookie
    except (OSError, http.client.HTTPException) as exc:
        save(evidence, {'timestamp': now(), 'method': method, 'url': url,
                        'http_status': status, 'transport_error_type': type(exc).__name__,
                        'error_summary': {'detail': 'no complete HTTP response'}})
        raise RuntimeError(f'{method} {path}: transport failure; see {evidence}') from None
    finally:
        conn.close()


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(password, ctl, connection_factory=http.client.HTTPConnection):
    cookie = None
    stage = 'pre-H5'
    try:
        require(all(ctl['baseline_compare']().values()), 'Pre-H5 baseline drift')
        baseline = json.loads((ctl['OUT'] / 'baseline.json').read_text())
        host, port = baseline['config_selected']['bind'].rsplit(':', 1)
        def connect():
            return connection_factory(host, int(port), timeout=30)
        stage = 'H5-login'
        payload = json.dumps({'username': 'admin', 'password': password})
        password = None
        raw, cookie = request(connect(), 'POST', '/api/auth/login', ctl['save'],
                              ctl['now'], 'h5-login-response.json', body=payload,
                              headers={'Content-Type': 'application/json', 'Connection': 'close'})
        payload = raw = None
        require(bool(cookie), 'Login HTTP 200 without session cookie')
        summaries = []
        for app in APPS:
            stage = 'H5-mapping-' + app
            root = pathlib.Path('/DATA/AppData') / app
            require(root.is_dir(), 'AppData directory missing: ' + app)
            require(not any((root / name).exists() for name in COMPOSE_NAMES),
                    'Local Compose found: ' + app)
            native = '/var/lib/casaos/apps/' + app + '/docker-compose.yml'
            require(pathlib.Path(native).is_file(), 'Native source missing: ' + app)
            require(not ctl['connections'](), 'External connection during H5')
            path = '/api/admin/storage/casaos/apps/' + urllib.parse.quote(app, safe='')
            raw, _ = request(connect(), 'GET', path, ctl['save'], ctl['now'],
                             'h5-response-' + app + '.json',
                             headers={'Cookie': cookie, 'Connection': 'close'})
            try:
                mapping = json.loads(raw)
            except (ValueError, UnicodeError):
                raise RuntimeError('Mapping HTTP 200 with invalid JSON: ' + app) from None
            raw = None
            require(isinstance(mapping, dict) and not mapping.get('mappingError'),
                    'Mapping shape/error gate failed: ' + app)
            require(mapping.get('app') == app and mapping.get('composePath') == native,
                    'Mapping identity mismatch: ' + app)
            require(isinstance(mapping.get('services'), list) and bool(mapping['services']),
                    'No mapping services: ' + app)
            services = []
            for service in mapping['services']:
                env = service.get('environment', [])
                require(isinstance(env, list) and all(isinstance(n, str) and
                        re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', n) for n in env),
                        'Environment names-only gate failed: ' + app)
                services.append({'environment_variable_names': env,
                                 'port_count': len(service.get('ports', [])),
                                 'volume_count': len(service.get('volumes', []))})
            mapping = None
            summaries.append({'app': app, 'timestamp': ctl['now'](), 'http_status': 200,
                              'no_local_compose': True, 'native_path_matches': True,
                              'mapping_error_absent': True, 'services': services})
            ctl['save']('h5-mapping-summaries.json', {'apps': summaries})
            require(all(ctl['baseline_compare']().values()), 'Baseline drift after ' + app)
        cookie = None
        stage = 'H6'
        checks = ctl['baseline_compare']()
        helper = ctl['service'](ctl['UNIT'])
        h3 = json.loads((ctl['OUT'] / 'h3-verification.json').read_text())
        checks.update({
            'helper_stable': helper == h3['service'],
            'helper_process_hash': ctl['sha']('/proc/' + helper['MainPID'] + '/exe') == h3['executable_sha256'],
            'helper_parent': ctl['meta']('/run/rast-storage') == h3['parent'],
            'helper_socket': ctl['meta']('/run/rast-storage/helper.sock') == h3['socket'],
            'nine_mappings': len(summaries) == 9,
        })
        ctl['save']('h6-verification.json', {'timestamp': ctl['now'](), 'checks': checks,
                                           'result': 'PASS' if all(checks.values()) else 'FAIL'})
        require(all(checks.values()), 'H6 preservation failure')
        return {'result': 'H5_H6_PASS', 'app_count': len(summaries)}
    except BaseException as exc:
        password = cookie = None
        # Only our controlled RuntimeErrors are safe to print; never repr(raw).
        error = str(exc) if isinstance(exc, RuntimeError) else type(exc).__name__
        result = {'result': 'H5_H6_FAILED', 'stage': stage, 'error': error,
                  'rollback': ctl['rollback']()}
        ctl['save']('h5-failure.json', result)
        return result
    finally:
        password = cookie = None
