"""Opt-in real IPv4 and forwarding test on a small Incus VM. Requires KVM."""
import socket
import secrets
import sys
import tempfile
import subprocess
from pathlib import Path

from incus_consoles import incus, test, wait
from incus_networking import ECHO

owned = []

def scenario(api, instance, start, stop, port, token):
    suffix = secrets.token_hex(3)
    name = f'vmnet{suffix}'
    base = f'10.244.{secrets.randbelow(200)+10}'
    result = api('POST', '/v1/networks', {
        'name': name, 'ipv4': {'address': base + '.1/24',
            'dhcp_ranges': [base + '.100-' + base + '.200']},
    }, expected=201)
    owned.append((name, result['network']['config']['security.acls']))
    api('POST', '/v1/ip-pools', {
        'name': 'vm', 'network': name, 'addresses': [base + '.10'],
    }, expected=201)
    with socket.socket() as sock:
        sock.bind((base + '.1', 0))
        listen_port = sock.getsockname()[1]
    api('POST', '/v1/port-pools', {
        'name': 'vm', 'network': name, 'listen_address': base + '.1', 'protocol': 'tcp',
        'ports': [{'start': listen_port, 'end': listen_port}],
    }, expected=201)
    route, vm = instance(networking={
        'interfaces': [{'name': 'eth0', 'network': name, 'ipv4': {'pool': 'vm'}}],
        'ports': [{'name': 'smoke', 'pool': 'vm', 'interface': 'eth0', 'guest_port': 30730}],
    }, kind='virtual-machine', config={'limits.cpu': '1', 'limits.memory': '768MiB'})
    status = api('GET', route + '/networking')
    assert status['interfaces'][0]['addresses'][0]['address'] == base + '.10'
    assert status['ports'][0]['state'] == 'applied'
    iface = incus('exec', f'local:{vm}', '--', '/bin/sh', '-c',
                 "ip -o link show | grep -v ' lo:' | cut -d: -f2 | head -n1 | tr -d ' '").stdout.strip()
    assert iface
    incus('exec', f'local:{vm}', '--', 'ip', 'link', 'set', iface, 'up')
    incus('exec', f'local:{vm}', '--', 'ip', '-4', 'addr', 'replace', base + '.10/24', 'dev', iface)
    incus('exec', f'local:{vm}', '--', 'ip', '-4', 'route', 'replace', 'default', 'via', base + '.1', 'dev', iface)
    with tempfile.TemporaryDirectory() as path:
        executable = Path(path) / 'echo'
        subprocess.run(['cc', '-static', '-x', 'c', '-', '-o', str(executable)], input=ECHO, text=True, check=True)
        incus('file', 'push', '--mode=0755', str(executable), f'local:{vm}/usr/local/bin/vnode-network-echo')
    incus('exec', f'local:{vm}', '--', 'systemd-run', '--unit=vnode-network-echo', '/usr/local/bin/vnode-network-echo', '30730')
    data = b'VM TCP verified'

    def reachable():
        try:
            with socket.create_connection((base + '.1', listen_port), timeout=1) as conn:
                conn.sendall(data)
                answer = conn.recv(512)
                return answer in (data,) or b'HTTP/' in answer
        except OSError:
            return False
    wait(reachable, 30)
    print('Verified IPv4 allocation and TCP forwarding through a disposable Incus VM.', flush=True)

if __name__ == '__main__':
    try:
        test(Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve(), scenario)
    finally:
        for name, acl in reversed(owned):
            incus('network', 'delete', f'local:{name}', check=False)
            incus('network', 'acl', 'delete', f'local:{acl}', check=False)
