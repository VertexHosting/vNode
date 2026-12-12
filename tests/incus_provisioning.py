"""Opt-in real Incus provisioning test. Build the workspace first."""
import base64
import sys
from pathlib import Path

from incus_consoles import incus, test, wait, websocket


def setup(script, application=None, timeout=30):
    return {
        'blueprint': {'identifier': 'dev.vertex.provisioning-test', 'version': '1.0.0'},
        'installation': {
            'script': script,
            'timeout_seconds': timeout,
            'environment': {'TEST_VALUE': '$(touch /tmp/vnode-expanded)\nwith a trailing newline\n'},
            'assets': [{
                'path': 'Configuration/Message.txt',
                'data_base64': base64.b64encode(b'from asset\n').decode(),
            }],
        },
        'application': application,
    }


def scenario(api, instance, start, stop, port, token):
    script = """set -eu
test "$(id -u)" = 0
getent group vngame >/dev/null || groupadd --system vngame
id vnapp >/dev/null 2>&1 || useradd --system --user-group --home-dir /srv/provision-smoke vnapp
install -d -o vnapp -g vngame -m 0750 /srv/provision-smoke
test -z "${API_TOKEN+x}"
test ! -e /tmp/vnode-expanded
cp Configuration/Message.txt /srv/provision-smoke/asset
wc -c < Resources/Large.bin > /srv/provision-smoke/asset-size
printf '%s' "$TEST_VALUE" > /srv/provision-smoke/value
printf 'installer started\\n'
sleep 3
head -c 90000 /dev/zero | tr '\\000' 'x'
printf '\\ninstallation finished\\n'
"""
    application = {
        'name': 'Provisioning smoke test', 'command': '/bin/sh',
        'user': 'vnapp', 'group': 'vngame',
        'args': ['-c', 'id -u > uid; id -g > gid; id -G > groups; echo "$HOME" > home; '
                         'grep ^NoNewPrivs /proc/self/status > privileges; echo app-online; while IFS= read -r line; do '
                         'if [ "$line" = quit ]; then printf stopped > stopped; exit 0; fi; '
                         'echo "received:$line"; done'],
        'working_directory': '/srv/provision-smoke',
        'stop_command': 'quit', 'start_automatically': True,
    }
    request = setup(script, application)
    large = b'\x00' * (2 * 1024 * 1024)
    request['installation']['assets'].append({
        'path': 'Resources/Large.bin',
        'data_base64': base64.b64encode(large).decode(),
    })
    base, guest = instance(request)
    status_url = base + '/provisioning'
    app_url = base + '/applications/' + base.rsplit('/', 1)[1]

    def read_file(filename):
        return incus('exec', f'local:{guest}', '--', 'cat', '/srv/provision-smoke/' + filename).stdout

    def status():
        return api('GET', status_url)

    def complete(attempt=None):
        def done():
            state = status()
            if attempt is not None and state['attempt'] != attempt:
                return False
            assert state['state'] not in ('failed', 'interrupted'), state
            return state['state'] == 'succeeded'
        wait(done, 120)
        return status()

    api('GET', status_url, expected=401, auth=False)
    api('POST', base + '/reinstall', expected=409)
    api('POST', base + '/stop', expected=409)
    wait(lambda: 'installer started' in status()['output'] or status()['state'] == 'failed', 90)
    first = complete()
    assert first['stage'] == 'complete'
    assert first['blueprint'] == request['blueprint']
    assert first['application_id'] == app_url.rsplit('/', 1)[1]
    assert int(read_file('asset-size')) == len(large)
    assert first['truncated'] and len(first['output'].encode()) <= 65536
    assert first['output'].endswith('installation finished\n')
    assert read_file('asset') == 'from asset\n'
    assert read_file('value') == request['installation']['environment']['TEST_VALUE']
    with websocket(port, app_url + '/console', token) as viewer:
        assert viewer.status == 101
        viewer.until(b'app-online', console=True)
        viewer.text({'type': 'input', 'data': 'ping\n'})
        viewer.until(b'received:ping', console=True)
    uid = incus('exec', guest, '--', 'id', '-u', 'vnapp').stdout.strip()
    gid = incus('exec', guest, '--', 'getent', 'group', 'vngame').stdout.split(':')[2]
    assert uid != '0' and read_file('uid').strip() == uid
    assert gid != '0' and read_file('gid').strip() == gid
    assert read_file('groups').strip() == gid
    assert read_file('home').strip() == '/srv/provision-smoke'
    assert read_file('privileges').split()[-1] == '1', read_file('privileges')
    print('Guest UID, group override, supplementary groups and no-new-privileges verified', flush=True)
    print('Initial install, asset and literal environment transfer, live bounded output, app startup and console passed', flush=True)

    incus('exec', f'local:{guest}', '--', '/bin/sh', '-c', 'printf durable > /srv/provision-smoke/customer')
    stop()
    start()
    retry = api('POST', base + '/reinstall', expected=202)
    api('POST', base + '/reinstall', expected=409)
    assert retry['attempt'] != first['attempt']
    complete(retry['attempt'])
    assert read_file('customer') == 'durable' and read_file('stopped') == 'stopped'
    assert api('GET', app_url)['status']['state'] == 'running'
    assert len(api('GET', base + '/applications')) == 1

    replacement = setup("printf replacement > /srv/provision-smoke/replacement", application)
    replacement['blueprint']['version'] = '2.0.0'
    third = api('POST', base + '/reinstall', {'provisioning': replacement}, expected=202)
    assert complete(third['attempt'])['blueprint']['version'] == '2.0.0'
    assert read_file('replacement') == 'replacement' and read_file('customer') == 'durable'
    print('Stored instructions survived vNode restart. Both reinstall modes preserved customer data and reused the app ID.', flush=True)

    for account in [{'user': 'root'}, {'user': '0'}, {'group': 'vngame', 'user': None}]:
        invalid = setup('exit 0', dict(application, **account))
        api('POST', base + '/reinstall', {'provisioning': invalid}, expected=400)

    for account in [{'user': 'vnmissing'}, {'group': 'vnmissing'}]:
        bad_app = dict(application, **account)
        bad_app['args'] = ['-c', 'touch /tmp/incorrect-fallback']
        api('POST', base + '/reinstall', {'provisioning': setup('exit 0', bad_app)}, expected=202)
        wait(lambda: status()['state'] == 'failed', 30)
        incus('exec', guest, '--', 'test', '!', '-e', '/tmp/incorrect-fallback')
    print('Missing accounts and invalid identities rejected', flush=True)

    invalid = setup("exit 0")
    invalid['installation']['assets'][0]['path'] = '../Escape'
    api('POST', base + '/reinstall', {'provisioning': invalid}, expected=400)

    bad = setup('sleep 30; touch /srv/provision-smoke/too-late', timeout=1)
    attempt = api('POST', base + '/reinstall', {'provisioning': bad}, expected=202)
    wait(lambda: status()['state'] == 'failed', 30)
    assert status()['attempt'] == attempt['attempt'] and 'timeout' in status()['message'], status()
    assert incus('exec', f'local:{guest}', '--', 'test', '!', '-e', '/srv/provision-smoke/too-late').returncode == 0

    interrupted = setup("printf 'before restart\\n'; sleep 20", timeout=10)
    attempt = api('POST', base + '/reinstall', {'provisioning': interrupted}, expected=202)
    wait(lambda: 'before restart' in status()['output'], 20)
    stop()
    start()
    state = status()
    assert state['state'] == 'interrupted' and state['attempt'] == attempt['attempt'], state
    assert 'before restart' in state['output']
    print('Timeout, interrupted process recovery and authenticated concurrency guards passed', flush=True)


if __name__ == '__main__':
    test(Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve(), scenario)
