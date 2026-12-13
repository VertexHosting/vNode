"""Opt-in real Incus test. Run with cargo build --workspace first."""

import base64
import http.client
import json
import os
import re
import secrets
import socket
import struct
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


def incus(*args, check=True):
    result = subprocess.run(['incus', *args], capture_output=True, text=True, timeout=30)
    if check and result.returncode:
        raise AssertionError((args, result.stderr))
    return result


class Socket:
    def __init__(self, port, path, token=None):
        self.socket = socket.create_connection(('127.0.0.1', port), timeout=12)
        self.reader = self.socket.makefile('rb')
        key = base64.b64encode(os.urandom(16)).decode()
        headers = [f'GET {path} HTTP/1.1', f'Host: 127.0.0.1:{port}', 'Connection: Upgrade',
                   'Upgrade: websocket', 'Sec-WebSocket-Version: 13', f'Sec-WebSocket-Key: {key}']
        if token:
            headers.append(f'Authorization: Bearer {token}')
        self.socket.sendall(('\r\n'.join(headers) + '\r\n\r\n').encode())
        self.status = int(self.reader.readline().split()[1])
        while self.reader.readline().strip():
            pass

    def send(self, opcode, data=b''):
        assert len(data) < 126
        mask = os.urandom(4)
        self.socket.sendall(bytes([128 | opcode, 128 | len(data)]) + mask
                            + bytes(byte ^ mask[index % 4] for index, byte in enumerate(data)))

    def text(self, data):
        self.send(1, json.dumps(data).encode())

    def receive(self):
        first, second = self.reader.read(2)
        size = second & 127
        if size == 126:
            size = struct.unpack('!H', self.reader.read(2))[0]
        elif size == 127:
            size = struct.unpack('!Q', self.reader.read(8))[0]
        return first & 15, self.reader.read(size)

    def until(self, wanted, *, console=False):
        output = b''
        for _ in range(80):
            kind, data = self.receive()
            if kind == 9:
                self.send(10, data)
            elif kind in (1, 2):
                if console:
                    message = json.loads(data)
                    assert message['type'] != 'error', message
                    if message['type'] == 'output':
                        output += message['data'].encode()
                else:
                    output += data
                if wanted in output:
                    return output
            elif kind == 8:
                raise AssertionError(f'WebSocket closed before {wanted!r}: {data!r}')
        raise AssertionError((wanted, output))

    def close(self):
        if self.status == 101:
            try:
                self.send(8, struct.pack('!H', 1000))
            except OSError:
                pass
        self.reader.close()
        self.socket.close()


@contextmanager
def websocket(port, path, token=None):
    connection = Socket(port, path, token)
    try:
        yield connection
    finally:
        connection.close()


def wait(check, timeout=45):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.15)
    raise AssertionError('Condition timed out')


def test(binary, scenario=None, default_bridge=""):
    pool = f'vnode-console-test-{secrets.token_hex(4)}'
    token = secrets.token_hex(32)
    instances = []
    with tempfile.TemporaryDirectory(prefix='vnode-consoles-') as tmp, socket.socket() as reservation:
        reservation.bind(('127.0.0.1', 0))
        port = reservation.getsockname()[1]
        reservation.close()
        env = dict(os.environ, VNODE_DEFAULT_BRIDGE=default_bridge, API_HOST=f'127.0.0.1:{port}', API_TOKEN=token, DB_DSN=f'{tmp}/db.sqlite', DB_DRIVER='turso',
                   INCUS_SOCKET_PATH='/var/lib/incus/unix.socket', INCUS_STORAGE_POOL=pool, INCUS_STORAGE_DRIVER='dir',
                   INCUS_STORAGE_SOURCE=f'{tmp}/pool', RUST_LOG='info', VNODE_DOCTOR='true')
        for name in ('VNODE_AGENT_SHA256', 'VNODE_AGENT_PATH', 'INCUS_STORAGE_DIR_QUOTA_SIZE_GIB', 'INCUS_STORAGE_LVM_THIN'):
            env.pop(name, None)
        log_path = Path(tmp) / 'vnode.log'
        process = None

        def api(method, path, body=None, expected=200, auth=True):
            client = http.client.HTTPConnection('127.0.0.1', port, timeout=150)
            headers = {'Content-Type': 'application/json'}
            if auth:
                headers['Authorization'] = f'Bearer {token}'
            try:
                client.request(method, path, None if body is None else json.dumps(body), headers)
                response = client.getresponse()
                raw = response.read()
                assert response.status == expected, (method, path, response.status, raw)
                return json.loads(raw)['data'] if raw and expected < 400 else None
            finally:
                client.close()

        def ready():
            client = http.client.HTTPConnection('127.0.0.1', port, timeout=1)
            try:
                client.request('GET', '/')
                return client.getresponse().status == 200
            except (OSError, http.client.HTTPException):
                return False
            finally:
                client.close()

        def start():
            nonlocal process
            with log_path.open('ab') as log:
                process = subprocess.Popen([binary], cwd=tmp, env=env, stdout=log, stderr=log)
            wait(ready, 75)

        def stop():
            if process and process.poll() is None:
                process.terminate()
                process.wait(timeout=10)

        def instance(provisioning=None, networking=None, kind="container", config=None, disk_size=None, on_created=None):
            request = {
                'name': 'console smoke test', 'type': kind, 'start': False,
                'devices': {'eth0': {'type': 'none'}},
                'source': {'type': 'image', 'alias': os.environ.get('VNODE_TEST_IMAGE', 'debian/13'),
                           'server': 'https://images.linuxcontainers.org', 'protocol': 'simplestreams',
                           'mode': 'pull', 'certificate': '', 'allow_inconsistent': False},
            }
            if provisioning is not None:
                request['provisioning'] = provisioning
            if networking is not None:
                request['networking'] = networking
            if disk_size is not None:
                request['devices']['root'] = {'type': 'disk', 'path': '/', 'size': disk_size}
            if config is not None:
                request['config'] = config
            managed = api('POST', '/v1/instances', request, expected=202)
            identifier = managed['id']
            guest = f'vnode-{identifier}'
            instances.append(guest)
            if on_created:
                on_created()
            route = f'/v1/instances/{identifier}'
            if provisioning is not None:
                assert managed['provisioning_url'] == route + '/provisioning'
                return route, guest
            wait(lambda: api('GET', route)['status'] == 'ready', 90)
            api('POST', route + '/start', expected=204)
            wait(lambda: incus('exec', f'local:{guest}', '--', 'systemctl', 'is-active', 'systemd-journald.service', check=False).returncode == 0)
            return route, guest

        try:
            start()
            if scenario is not None:
                scenario(api, instance, start, stop, port, token)
                return
            base, guest = instance()
            other, _ = instance()
            with websocket(port, base + '/terminal') as unauthorized:
                assert unauthorized.status == 401
            with websocket(port, base + '/terminal?cols=91&rows=35', token) as terminal:
                assert terminal.status == 101
                terminal.send(2, b'stty size; printf "terminal-ready\\n"\n')
                assert b'35 91' in terminal.until(b'35 91')
                terminal.text({'type': 'resize', 'cols': 102, 'rows': 44})
                time.sleep(.4)
                terminal.send(2, b'stty size\n')
                assert b'44 102' in terminal.until(b'44 102')
                terminal.send(2, b'printf "terminal-pid:%d\\n" "$$"\n')
                output = terminal.until(b'terminal-pid:')
                while not (pid := re.search(rb'terminal-pid:([0-9]+)\r?\n', output)):
                    output += terminal.receive()[1]
            wait(lambda: incus('exec', f'local:{guest}', '--', '/bin/sh', '-c', 'test ! -d "/proc/$1"', 'shell', pid[1].decode(), check=False).returncode == 0)
            print('Terminal authentication, input, output and resize verified', flush=True)

            assert api('GET', base + '/agent')['state'] == 'missing'
            api('POST', base + '/agent/install', expected=401, auth=False)
            config = {'name': 'smoke', 'command': '/bin/sh', 'working_directory': '/tmp',
                      'args': ['-c', 'echo "started:$LABEL:$(pwd)"; echo err-start >&2; '
                               'while IFS= read -r line; do echo "got:$line"; '
                               'case "$line" in quit) exit 7;; selfstop) exit 0;; esac; done'],
                      'environment': {'LABEL': 'instance'}, 'shutdown': {'timeout_seconds': 5, 'stdin': 'quit'}}
            app = api('POST', base + '/applications', config, expected=201)
            app_id = app['id']
            app_url = base + '/applications/' + app_id
            api('GET', other + '/applications/' + app_id, expected=404)
            api('POST', other + '/applications/' + app_id + '/start', expected=404)
            assert api('GET', base + '/agent')['state'] == 'healthy'
            assert api('POST', base + '/agent/install')['state'] == 'healthy'
            assert api('POST', app_url + '/start')['state'] == 'running'
            second = api('POST', base + '/applications', {**config, 'name': 'second'}, expected=201)
            assert len(api('GET', base + '/applications')) == 2
            api('POST', base + '/applications/' + second['id'] + '/start')

            with websocket(port, app_url + '/console', token) as first, websocket(port, app_url + '/console', token) as second_view:
                assert first.status == second_view.status == 101
                assert json.loads(first.receive()[1])['status']['state'] == 'running'
                assert b'started:instance:/tmp' in first.until(b'started:instance:/tmp', console=True)
                first.text({'type': 'input', 'data': 'two-viewers\n'})
                assert b'got:two-viewers' in first.until(b'got:two-viewers', console=True)
                assert b'got:two-viewers' in second_view.until(b'got:two-viewers', console=True)
            stop()
            start()
            assert api('GET', app_url)['status']['state'] == 'running'
            with websocket(port, app_url + '/console', token) as reconnected:
                assert b'got:two-viewers' in reconnected.until(b'got:two-viewers', console=True)
            print('Application isolation, multiple viewers, console input and history, and survival across vNode restart verified', flush=True)

            status = api('POST', app_url + '/stop')
            assert status['exit_code'] == 7, status
            api('POST', app_url + '/restart')
            assert api('POST', app_url + '/kill')['exit_code'] == 137
            api('POST', app_url + '/start')
            service = f'vnode-app-{app_id}.service'
            pid = incus('exec', f'local:{guest}', '--', 'systemctl', 'show', '-p', 'MainPID', '--value', service).stdout
            incus('exec', f'local:{guest}', '--', '/bin/sh', '-c',
                  'printf broken > /usr/local/lib/vnode-agent/.test-broken; chmod 755 /usr/local/lib/vnode-agent/.test-broken; mv -fT /usr/local/lib/vnode-agent/.test-broken /usr/local/lib/vnode-agent/vnode-agent')
            assert api('GET', base + '/agent')['state'] == 'unhealthy'
            incus('exec', f'local:{guest}', '--', '/bin/sh', '-c', 'printf broken > /etc/systemd/system/vnode-agent.service')
            assert api('GET', base + '/agent')['state'] == 'unhealthy'
            assert api('POST', base + '/agent/repair')['state'] == 'healthy'
            assert api('POST', base + '/agent/update')['state'] == 'healthy'
            assert api('GET', app_url)['status']['state'] == 'running'
            assert incus('exec', f'local:{guest}', '--', 'systemctl', 'show', '-p', 'MainPID', '--value', service).stdout == pid
            api('DELETE', base + '/agent', expected=204)
            assert api('GET', base + '/agent')['state'] == 'missing'
            incus('exec', f'local:{guest}', '--', 'systemctl', 'is-active', f'vnode-app-{app_id}.service')
            assert api('POST', base + '/agent/install')['state'] == 'healthy'
            with websocket(port, app_url + '/console', token) as closing:
                closing.text({'type': 'input', 'data': 'selfstop\n'})
                assert b'got:selfstop' in closing.until(b'got:selfstop', console=True)
            wait(lambda: api('GET', app_url)['status']['state'] == 'stopped')
            assert api('GET', app_url)['status']['exit_code'] == 0
            saved_exit = incus('exec', f'local:{guest}', '--', 'cat', f'/var/lib/vnode-agent/apps/{app_id}.exit')
            assert saved_exit.stdout == '0'
            api('DELETE', app_url, expected=204)
            api('GET', app_url, expected=404)
            print('Graceful stop, force kill, repair, update, uninstall and reinstall while retaining applications verified', flush=True)
        except Exception:
            print(log_path.read_text(), flush=True)
            raise
        finally:
            stop()
            for name in reversed(instances):
                result = incus('delete', '--force', f'local:{name}', check=False)
                if result.returncode and "Instance not found" not in result.stderr:
                    print(result.stderr, file=sys.stderr)
            if incus('query', f'local:/1.0/storage-pools/{pool}', check=False).returncode == 0:
                result = incus('storage', 'delete', f'local:{pool}', check=False)
                if result.returncode:
                    print(result.stderr, file=sys.stderr)


if __name__ == '__main__':
    test(Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve())
