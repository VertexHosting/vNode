"""Opt-in automatic network and direct port test, using private test bridges."""
import os
import secrets
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

from incus_consoles import incus, test, wait
from incus_networking import ECHO

bridge = 'vn' + secrets.token_hex(5)
edge = bridge + 'e'
listen = f'10.245.{secrets.randbelow(240)}.1'


def create_original(api, instance, start, stop, port, token):
    original.update(api('GET', '/v1/networks/' + bridge)['network']['config'])


def scenario(api, instance, start, stop, port, token):
    api('POST', '/v1/networks', {'name': edge, 'ipv4': {
        'address': listen + '/24', 'nat': False, 'dhcp': False}}, expected=201)
    network = api('GET', '/v1/networks/' + bridge)
    assert network['owned'] and network['network']['config'] == original
    api('DELETE', '/v1/networks/' + bridge, expected=409)
    edited = api('PUT', '/v1/networks/' + bridge, {
        'description': 'Recovered by vNode', 'ipv4': {'address': original['ipv4.address'],
        'dhcp_ranges': original['ipv4.dhcp.ranges'].split(',')}})
    assert edited['network']['description'] == 'Recovered by vNode'
    print('Recovered management of an existing bridge with a fresh database', flush=True)
    with socket.socket() as blocked:
        blocked.bind((listen, 0))
        blocked.listen()
        public = blocked.getsockname()[1]
        tcp = dict(name='minecraft', protocol='tcp', public_port=public, guest_port=25565)
        request = dict(start=False, source=dict(type='image', alias='debian/13', server='',
                       protocol='', mode='pull', certificate='', allow_inconsistent=False),
                       networking={'ports': [tcp]})
        api('POST', '/v1/instances', request, expected=409)
    route, guest = instance(networking={'ports': [tcp]}, on_created=lambda:
                            api('POST', '/v1/instances', request, expected=409))
    api('POST', '/v1/instances', request, expected=409)
    ports = route + '/networking/ports'
    view = api('GET', route + '/networking')
    assert view['ports'][0]['port']['listen_address'] == listen
    assert view['interfaces'][0]['network'] == bridge
    api('POST', ports, dict(tcp, name='duplicate'), expected=409)
    api('POST', ports, dict(tcp, name='udp', protocol='udp'), expected=201)
    api('DELETE', ports + '/minecraft', expected=204)
    api('POST', ports, tcp, expected=201)
    stop()
    start()
    assert api('GET', '/v1/networks/' + bridge)['network']['config'] == network['network']['config']
    print('Busy listener, duplicate, TCP/UDP, release, reuse and restart passed', flush=True)
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / 'echo'
        subprocess.run(['cc', '-static', '-x', 'c', '-', '-o', str(exe)], input=ECHO, text=True, check=True)
        incus('file', 'push', '--mode=0755', str(exe), f'local:{guest}/usr/local/bin/echo-test')
    incus('exec', guest, '--', 'systemd-run', '/usr/local/bin/echo-test', '25565')
    def traffic():
        try:
            for kind in (socket.SOCK_STREAM, socket.SOCK_DGRAM):
                with socket.socket(type=kind) as client:
                    client.settimeout(1)
                    client.connect((listen, public))
                    client.sendall(b'hello')
                    assert client.recv(128) == b'hello'
            return True
        except OSError:
            return False
    address = view['interfaces'][0]['addresses'][0]['address']
    try:
        wait(lambda: address in incus('exec', guest, '--', 'ip', '-4', 'addr').stdout, 8)
        print('Automatic DHCP passed', flush=True)
    except AssertionError:
        print('No DHCP lease. Using a static guest address for forwarding checks', flush=True)
        incus('exec', guest, '--', 'ip', 'addr', 'replace', address + '/20', 'dev', 'eth0')
        gateway = network['network']['config']['ipv4.address'].split('/')[0]
        incus('exec', guest, '--', 'ip', 'route', 'replace', 'default', 'via', gateway)
    wait(traffic, 20)
    print('TCP and UDP echo via automatic NAT passed', flush=True)


if __name__ == '__main__':
    os.environ['VNODE_PORT_LISTEN_ADDRESS'] = listen
    try:
        binary = Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve()
        original = {}
        test(binary, create_original, bridge)
        test(binary, scenario, bridge)
    finally:
        for name in (edge, bridge):
            acl = incus('network', 'get', name, 'security.acls', check=False).stdout.strip()
            if acl.startswith('vnode-'):
                incus('network', 'delete', name)
                incus('network', 'acl', 'delete', acl)
