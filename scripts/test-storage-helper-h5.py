#!/usr/bin/env python3
"""Offline response doubles: no helper, network, login, or host mutation."""
import json
import pathlib
import runpy
import unittest
import tempfile
from email.message import Message

h5 = runpy.run_path(str(pathlib.Path(__file__).with_name('storage-helper-h5.py')))


class Connection:
    host = '127.0.0.1'
    port = 8720
    def __init__(self, status, body):
        self.status, self.body = status, body
        self.headers = Message()
        self.headers.add_header('Set-Cookie', 'rast_session=TEST_COOKIE_PRIVATE; Path=/')
        self.closed = False
    def request(self, *args, **kwargs):
        pass
    def getresponse(self):
        return self
    def read(self, size):
        return self.body[:size]
    def close(self):
        self.closed = True


class ResponseEvidenceTests(unittest.TestCase):
    def call(self, status, body, path='/api/admin/storage/casaos/apps/alist'):
        saved = []
        conn = Connection(status, body)
        try:
            result = h5['request'](conn, 'POST' if path.endswith('login') else 'GET',
                                   path, lambda n, v: saved.append((n, v)),
                                   lambda: 'TEST_TIMESTAMP', 'response.json')
            error = None
        except RuntimeError as exc:
            result, error = None, str(exc)
        self.assertTrue(conn.closed)
        self.assertEqual(len(saved), 1)
        record = saved[0][1]
        self.assertEqual(record['http_status'], status)
        self.assertEqual(record['timestamp'], 'TEST_TIMESTAMP')
        self.assertEqual(record['url'], 'http://127.0.0.1:8720' + path)
        return record, result, error

    def test_mapping_failure_saved_before_exception(self):
        record, _, error = self.call(503, b'{"error":"cannot connect to the storage helper: Permission denied"}')
        self.assertIn('HTTP 503', error)
        self.assertIn('permission denied', record['error_summary']['diagnostics'])

    def test_login_failure_saved_and_secret_fields_omitted(self):
        record, _, error = self.call(401, json.dumps({
            'error': 'invalid credentials password=TEST_PASSWORD_PRIVATE token=TEST_TOKEN_PRIVATE',
            'token': 'TEST_TOKEN_PRIVATE', 'cookie': 'TEST_COOKIE_PRIVATE',
        }).encode(), '/api/auth/login')
        self.assertIn('HTTP 401', error)
        encoded = json.dumps(record)
        for secret in ('TEST_PASSWORD_PRIVATE', 'TEST_TOKEN_PRIVATE', 'TEST_COOKIE_PRIVATE'):
            self.assertNotIn(secret, encoded)
        self.assertIn('invalid credentials', record['error_summary']['diagnostics'])

    def test_nested_error_projection(self):
        record, _, _ = self.call(500, b'{"error":{"message":"cannot read /private/TEST_SECRET: no such file or directory"}}')
        self.assertIn('no such file or directory', record['error_summary']['diagnostics'])
        self.assertNotIn('TEST_SECRET', json.dumps(record))

    def test_non_json_not_persisted(self):
        record, _, _ = self.call(502, b'<html>TEST_PASSWORD_PRIVATE TEST_COOKIE_PRIVATE</html>')
        self.assertNotIn('TEST_', json.dumps(record['error_summary']))
        self.assertEqual(record['error_summary']['format'], 'non-json')

    def test_success_body_and_cookie_never_persisted(self):
        record, result, error = self.call(200, b'{"token":"TEST_TOKEN_PRIVATE"}', '/api/auth/login')
        self.assertIsNone(error)
        self.assertEqual(result[1], 'rast_session=TEST_COOKIE_PRIVATE')
        self.assertNotIn('TEST_TOKEN_PRIVATE', json.dumps(record))
        self.assertNotIn('TEST_COOKIE_PRIVATE', json.dumps(record))

    def test_login_gate_records_before_rollback(self):
        with tempfile.TemporaryDirectory() as directory:
            out = pathlib.Path(directory)
            (out / 'baseline.json').write_text(json.dumps({'config_selected': {'bind': '127.0.0.1:8720'}}))
            saved = {}
            def rollback():
                self.assertEqual(saved['h5-login-response.json']['http_status'], 401)
                return {'result': 'TEST_ROLLBACK'}
            ctl = {'OUT': out, 'baseline_compare': lambda: {'stable': True},
                   'now': lambda: 'TIME', 'save': lambda n, v: saved.update({n: v}),
                   'rollback': rollback}
            result = h5['run']('TEST_PASSWORD_PRIVATE', ctl,
                               lambda *a, **kw: Connection(401, b'{"error":"invalid credentials"}'))
            self.assertEqual(result['stage'], 'H5-login')
            self.assertEqual(result['rollback']['result'], 'TEST_ROLLBACK')
            self.assertNotIn('TEST_PASSWORD_PRIVATE', json.dumps(saved))

    def test_read_failure_preserves_numeric_status(self):
        class Interrupted(Connection):
            def read(self, size):
                raise OSError('TEST_TOKEN_PRIVATE')
        saved = []
        with self.assertRaisesRegex(RuntimeError, 'transport failure'):
            h5['request'](Interrupted(503, b''), 'GET', '/api/admin/storage/casaos/apps/alist',
                          lambda n, v: saved.append(v), lambda: 'TIME', 'error.json')
        self.assertEqual(saved[0]['http_status'], 503)
        self.assertNotIn('TEST_TOKEN_PRIVATE', json.dumps(saved))

    def test_transport_failure_is_safe(self):
        class Broken(Connection):
            def request(self, *args, **kwargs):
                raise OSError('TEST_PASSWORD_PRIVATE')
        saved = []
        conn = Broken(0, b'')
        with self.assertRaisesRegex(RuntimeError, 'transport failure'):
            h5['request'](conn, 'GET', '/api/admin/storage/casaos/apps/alist',
                          lambda n, v: saved.append(v), lambda: 'TIME', 'error.json')
        self.assertIsNone(saved[0]['http_status'])
        self.assertNotIn('TEST_PASSWORD_PRIVATE', json.dumps(saved))
        self.assertTrue(conn.closed)


if __name__ == '__main__':
    unittest.main()
