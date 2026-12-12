"""Opt-in real Incus file operations. Requires KVM and Debian 13 images."""
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import socket
import sys
import tarfile
import time
from urllib.parse import urlencode

from incus_consoles import incus, test


def scenario(api, instance, start, stop, port, token):
    for kind in ('container', 'virtual-machine'):
        base, guest = instance(kind=kind, config={'limits.cpu': '1', 'limits.memory': '768MiB'})
        root = base + '/files'
        print('Testing', kind, flush=True)

        def request(method, endpoint, body=None, expected=200, **query):
            conn = http.client.HTTPConnection('127.0.0.1', port, timeout=90)
            try:
                url = root + endpoint + ('?' + urlencode(query) if query else '')
                conn.request(method, url, body, {'Authorization': 'Bearer ' + token})
                r = conn.getresponse()
                raw = r.read()
                assert r.status == expected, (url, r.status, raw[:400])
                if expected != 200:
                    return
                if endpoint == '/download':
                    return raw
                return json.loads(raw)['data']
            finally:
                conn.close()

        def action(name, path, expected=200, **kwargs):
            payload = dict(action=name, path=path, **kwargs)
            if name in ('copy', 'compress', 'extract') or kwargs.get('recursive'):
                conn = http.client.HTTPConnection('127.0.0.1', port, timeout=90)
                try:
                    conn.request('POST', root, json.dumps(payload),
                                 {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
                    r = conn.getresponse()
                    raw = r.read()
                    assert r.status == expected, (name, r.status, raw[:400])
                    if expected == 200:
                        frames = [json.loads(line) for line in raw.splitlines()]
                        assert frames[0]['data']['progress']['entries'] > 0
                        assert frames[-1]['data']['state'] == 'complete', frames
                finally:
                    conn.close()
            else:
                api('POST', root, payload, expected=expected)

        api('GET', root + '?path=/', auth=False, expected=401)
        api('PUT', root + '/upload?path=/nope', auth=False, expected=401)
        api('GET', '/v1/instances/unknown/files?path=/', expected=404)
        request('GET', '/text', path_unused='bad', expected=400)
        request('GET', '/text', **{'path': '/../etc/passwd'}, expected=400)
        action('mkdir', '/nested')
        action('mkdir', '/nested/deeper')
        action('create', '/nested/deeper/a')
        action('create', '/nested/deeper/a', expected=409)
        api('PUT', root + '/text?path=/nested/deeper/a', {'text': 'test'}, expected=409)
        api('PUT', root + '/text?path=/nested/deeper/a&overwrite=true', {'text': 'test 🥀'})
        assert api('GET', root + '/text?path=/nested/deeper/a')['text'] == 'test 🥀'
        action('chmod', '/nested/deeper/a', mode='0640')
        api('PUT', root + '/text?path=/nested/deeper/a&overwrite=true', {'text': 'test 🥀'})
        entry = api('GET', root + '?path=/nested/deeper')['entries'][0]
        assert entry['mode'] == '0640' and entry['name'] == 'a', entry
        action('move', '/nested/deeper/a', destination='/nested/moved')
        action('copy', '/nested', destination='/copy')
        action('compress', '/copy', destination='/files.tar.gz')
        action('extract', '/files.tar.gz', destination='/unpacked')
        assert api('GET', root + '/text?path=/unpacked/copy/moved')['text'] == 'test 🥀'
        action('delete', '/unpacked', expected=409)
        action('delete', '/unpacked', recursive=True)
        print('Metadata, edits, permissions, move, copy and archives passed', flush=True)
        incus('exec', 'local:' + guest, '--', 'ln', '-s', '/etc', '/srv/escape')
        request('GET', '/download', path='/escape/passwd', expected=403)
        request('PUT', '/upload', b'blocked', path='/escape/x', expected=403)
        action('delete', '/escape')
        for index, name in enumerate(['../escape', '/absolute', 'link', 'large']):
            archive = io.BytesIO()
            with tarfile.open(fileobj=archive, mode='w:gz') as tar:
                info = tarfile.TarInfo(name)
                if name == 'link':
                    info.type = tarfile.SYMTYPE
                    info.linkname = '/etc'
                if name == 'large':
                    info.size = 3 << 20
                tar.addfile(info, io.BytesIO(bytes(info.size)))
            request('PUT', '/upload', archive.getvalue(), path='/bad'+str(index))
            action('extract', '/bad'+str(index), destination='/blocked', expected=413 if name=='large' else 400)
            api('GET', root + '?path=/blocked', expected=404)
        print('Traversal, links and archive limits passed', flush=True)
        action('create', '/private')
        incus('exec', 'local:' + guest, '--', 'ln', '/srv/private', '/srv/hard')
        request('GET', '/download', path='/hard', expected=403)
        request('PUT', '/upload', iter([bytes(1 << 20)] * 21), path='/too-big', expected=413)
        request('GET', '/download', path='/too-big', expected=404)
        data = os.urandom(16 << 20)
        assert request('PUT', '/upload', iter([data[i:i+65536] for i in range(0,len(data),65536)]),
                       path='/big')['bytes'] == len(data)
        assert hashlib.sha256(request('GET', '/download', path='/big')).digest() == hashlib.sha256(data).digest()
        request('GET', '/text', path='/big', expected=413)
        with socket.create_connection(('127.0.0.1',port)) as sock:
            sock.sendall((f'PUT {root}/upload?path=/nested/moved&overwrite=true HTTP/1.1\r\n'
                          f'Host: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: 1000000\r\n\r\n'
                          'incomplete').encode())
            time.sleep(.5)
        time.sleep(.3)
        assert api('GET', root + '/text?path=/nested/moved')['text'] == 'test 🥀'
        print('16 MiB streaming round trip and interrupted overwrite passed', flush=True)
        assert api('GET', base + '/agent')['state'] == 'missing'
        if kind == 'container':
            app = api('POST', base + '/applications', {
                'name': 'scoped', 'command': '/bin/true', 'working_directory': '/srv/nested'
            }, expected=201)
            scope = {'application_id': app['id']}
            assert request('GET', '/text', path='/moved', **scope)['text'] == 'test 🥀'
            request('GET', '/download', path='/big', expected=404, **scope)
            request('GET', '/download', path='/../big', expected=400, **scope)
            request('GET', '/download', path='/big', application_id='0'*32, expected=404)
            print('Application scope verified', flush=True)
        api('POST', base + '/stop', expected=204)
        api('GET', root + '?path=/', expected=409)


if __name__ == '__main__':
    os.environ.update(VNODE_FILES_ROOT='/srv', VNODE_FILES_OPERATION_BYTES=str(2 << 20),
                      VNODE_FILES_UPLOAD_BYTES=str(20 << 20), VNODE_FILES_REQUIRE_APP='false')
    test(Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve(), scenario)
