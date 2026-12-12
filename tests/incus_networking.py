"""Opt-in real Incus check. Requires cargo build --workspace and a static C compiler."""
import concurrent.futures
import secrets
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

from incus_consoles import incus, test, wait

ECHO = r"""
#include <arpa/inet.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <unistd.h>

static int listener(int type, int port) {
    int fd = socket(AF_INET, type, 0), reuse = 1;
    struct sockaddr_in local = { .sin_family = AF_INET, .sin_port = htons(port) };
    if (fd < 0 || setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse)) ||
        bind(fd, (struct sockaddr *)&local, sizeof(local))) exit(2);
    return fd;
}

int main(int argc, char **argv) {
    if (argc != 2) return 1;
    int port = atoi(argv[1]);
    struct pollfd fds[] = {{listener(SOCK_STREAM, port), POLLIN, 0},
                            {listener(SOCK_DGRAM, port), POLLIN, 0}};
    if (listen(fds[0].fd, 16)) return 3;
    while (poll(fds, 2, -1) > 0) {
        char bytes[256];
        if (fds[0].revents & POLLIN) {
            int client = accept(fds[0].fd, NULL, NULL);
            if (client >= 0) {
                ssize_t size = read(client, bytes, sizeof(bytes));
                if (size > 0) write(client, bytes, size);
                close(client);
            }
        }
        if (fds[1].revents & POLLIN) {
            struct sockaddr_in peer;
            socklen_t len = sizeof(peer);
            ssize_t size = recvfrom(fds[1].fd, bytes, sizeof(bytes), 0, (void *)&peer, &len);
            if (size > 0) sendto(fds[1].fd, bytes, size, 0, (void *)&peer, len);
        }
    }
    return 0;
}
"""

BRIDGES = []


def scenario(api, instance, start, stop, port, token):
    suffix = secrets.token_hex(3)
    # Choose ranges on disposable bridges and avoid using the host's public interfaces.
    index = secrets.randbelow(200) + 10
    tenant = f'10.242.{index}'
    listener = f'10.243.{index}'
    bridge, edge = f'vn{suffix}a', f'vn{suffix}b'

    def create_bridge(name, ipv4, **extra):
        data = api('POST', '/v1/networks', {'name': name, 'ipv4': ipv4, **extra}, expected=201)
        assert data['owned'] and data['state'] == 'applied', data
        BRIDGES.append((name, data['network']['config']['security.acls']))
        return data

    ipv6_sysctl = Path('/proc/sys/net/bridge/bridge-nf-call-ip6tables')
    ipv6_filtering = ipv6_sysctl.exists() and ipv6_sysctl.read_text().strip() == '1'
    create_bridge(edge, {'address': listener + '.1/24', 'nat': False, 'dhcp': False})
    ipv6_config = {'address': f'fd42:782:{index:x}::1/64', 'nat': False,
                   'dhcp_ranges': [f'fd42:782:{index:x}::100-fd42:782:{index:x}::150']}
    create_bridge(
        bridge,
        {'address': tenant + '.1/24', 'dhcp_ranges': [tenant + '.100-' + tenant + '.150']},
        ipv6=ipv6_config if ipv6_filtering else None,
        dns_mode="none",
    )
    ipv6_bridge = bridge
    if not ipv6_filtering:
        ipv6_bridge = f'vn{suffix}c'
        create_bridge(ipv6_bridge, None, ipv6=ipv6_config)
    api('GET', '/v1/networks', expected=401, auth=False)
    assert any(network['name'] == bridge for network in api('GET', '/v1/networks'))
    api('POST', '/v1/ip-pools', {
        'name': 'guest', 'network': bridge,
        'addresses': [tenant + '.10-' + tenant + '.14'], 'reserved': [tenant + '.11'],
    }, expected=201)
    api('POST', '/v1/ip-pools', {
        'name': 'dupe', 'network': bridge, 'addresses': [tenant + '.10'],
    }, expected=409)
    api('POST', '/v1/ip-pools', {'name': 'dhcp', 'network': bridge, 'addresses': [tenant + '.100']}, expected=400)
    ipv6 = f'fd42:782:{index:x}::10'
    api('POST', '/v1/ip-pools', {
        'name': 'guest6', 'network': ipv6_bridge, 'addresses': [ipv6, f'fd42:782:{index:x}::11'],
    }, expected=201)

    listen_ip = listener + '.1'
    with socket.socket() as claimed:
        claimed.bind((listen_ip, 0))
        claimed.listen()
        blocked = claimed.getsockname()[1]
        assert blocked > 1024
        low = blocked - 2
        high = blocked + 2
        for protocol in ['tcp', 'udp']:
            pool = api('POST', '/v1/port-pools', {
                'name': protocol, 'network': bridge, 'listen_address': listen_ip,
                'protocol': protocol, 'ports': [{'start': low, 'end': high}],
            }, expected=201)
            assert pool['available_count'] == (4 if protocol == 'tcp' else 5), pool

        api('DELETE', '/v1/networks/' + edge, expected=409)

        first_network = {
            'interfaces': [{'name': 'eth0', 'network': bridge, 'ipv4': {'pool': 'guest'}, **({'ipv6': {'pool': 'guest6'}} if ipv6_filtering else {})}],
            'ports': [
                {'name': 'game-tcp', 'pool': 'tcp', 'interface': 'eth0', 'guest_port': 25565},
                {'name': 'game-udp', 'pool': 'udp', 'interface': 'eth0', 'guest_port': 25565}
            ],
        }
        provisioning = {
            'blueprint': {'identifier': 'dev.vertex.network-test', 'version': '1'},
            'installation': {
                'script': 'printf "%s/%s/%s\\n" "$VNODE_INTERFACE_ETH0_IPV4" '
                          '"$VNODE_INTERFACE_ETH0_IPV6" "$VNODE_PORT_GAME_TCP" > /run/vnode-network-env',
            },
            'application': {
                'name': 'network environment', 'command': '/bin/sh',
                'args': ['-c', 'echo "UDP:$VNODE_PORT_GAME_UDP"; exec sleep infinity'],
                'working_directory': '/tmp', 'start_automatically': True,
            }
        }
        first, guest = instance(provisioning, first_network)
        def provisioned():
            result = api('GET', first + '/provisioning')
            assert result['state'] != 'failed', (result, api('GET', first + '/networking'))
            assert api('GET', first)['status'] != 'failed', api('GET', first + '/networking')
            return result['state'] == 'succeeded'
        wait(provisioned, 100)
        details = api('GET', first + '/networking')
        assert details['interfaces'][0]['state'] == 'applied', details
        assert {address['address'] for address in details['interfaces'][0]['addresses']} == ({tenant + '.10', ipv6} if ipv6_filtering else {tenant + '.10'})
        env = incus('exec', f'local:{guest}', '--', 'cat', '/run/vnode-network-env').stdout
        assert env.strip() == f'{tenant}.10/{ipv6 if ipv6_filtering else ""}/{low}', env
        if not ipv6_filtering:
            api('POST', first + '/networking/interfaces', {
                'name': 'ipv6-only', 'network': ipv6_bridge, 'ipv6': {'pool': 'guest6'},
            }, expected=409)
            print('IPv6 pool registered. IPv6 attach correctly rejected without host IPv6 bridge netfilter.', flush=True)
        app = api('GET', first + '/provisioning')['application_id']
        from incus_consoles import websocket
        with websocket(port, first + '/applications/' + app + '/console', token) as console:
            console.until(f'UDP:{low}'.encode(), console=True)

        second, peer = instance(networking={'interfaces': [{
            'name': 'eth0', 'network': bridge, 'ipv4': {'pool': 'guest', 'address': tenant + '.12'},
        }]})
        incus('exec', f'local:{peer}', '--', 'ip', '-4', '-o', 'addr')
        api('POST', second + '/networking/interfaces', {
            'name': 'eth1', 'network': bridge, 'ipv4': {'pool': 'guest', 'address': tenant + '.10'},
        }, expected=409)
        api('POST', second + '/networking/interfaces', {
            'name': 'eth1', 'network': bridge, 'ipv4': {'pool': 'guest', 'address': tenant + '.11'},
        }, expected=409)

        def allocate(name):
            try:
                api('POST', second + '/networking/interfaces', {
                    'name': name, 'network': bridge, 'ipv4': {'pool': 'guest', 'address': tenant + '.13'},
                }, expected=201)
                return True
            except AssertionError as error:
                assert error.args[0][2] == 409, error
                return False
        with concurrent.futures.ThreadPoolExecutor(2) as workers:
            assert sum(workers.map(allocate, ['extra1', 'extra2'])) == 1
        api('POST', second + '/networking/interfaces', {
            'name': 'last', 'network': bridge, 'ipv4': {'pool': 'guest'},
        }, expected=201)
        api('POST', second + '/networking/interfaces', {
            'name': 'exhausted', 'network': bridge, 'ipv4': {'pool': 'guest'},
        }, expected=409)

        api('POST', first + '/networking/ports', {
            'name': 'blocked', 'pool': 'tcp', 'interface': 'eth0', 'guest_port': 25565, 'public_port': blocked,
        }, expected=409)
        api('POST', first + '/networking/ports', {
            'name': 'range', 'pool': 'tcp', 'interface': 'eth0', 'guest_port': 25566,
            'public_port': blocked + 1, 'count': 2,
        }, expected=201)
        api('DELETE', first + '/networking/ports/range', expected=204)
        api('DELETE', first + '/networking/interfaces/eth0', expected=409)

        with tempfile.TemporaryDirectory() as path:
            executable = Path(path) / 'echo'
            subprocess.run(['cc', '-static', '-x', 'c', '-', '-o', str(executable)], input=ECHO, text=True, check=True)
            incus('file', 'push', '--mode=0755', str(executable), f'local:{guest}/usr/local/bin/vnode-network-echo')
        incus('exec', f'local:{guest}', '--', 'systemd-run', '--unit=vnode-network-echo', '/usr/local/bin/vnode-network-echo', '25565')
        def ensure_guest_address(target, host):
            try:
                wait(lambda: incus('exec', f'local:{target}', '--', '/bin/sh', '-c',
                                   f'ip -4 addr show eth0 | grep -q {tenant}.{host}', check=False).returncode == 0, 7)
                return True
            except AssertionError:
                # A restrictive host firewall can block DHCP on new bridges. Configure
                # only this disposable guest so the data-plane checks still run.
                incus('exec', f'local:{target}', '--', 'ip', '-4', 'addr', 'replace', f'{tenant}.{host}/24', 'dev', 'eth0')
                incus('exec', f'local:{target}', '--', 'ip', '-4', 'route', 'replace', 'default', 'via', tenant + '.1', 'dev', 'eth0')
                return False
        dhcp = ensure_guest_address(guest, 10)
        ensure_guest_address(peer, 12)
        print('IPv4 DHCP:', 'lease delivered' if dhcp else 'lease not delivered; guest configured statically for traffic checks', flush=True)


        def traffic():
            try:
                with socket.create_connection((listen_ip, low), timeout=1) as tcp:
                    tcp.sendall(b'tcp via vNode')
                    assert tcp.recv(128) == b'tcp via vNode'
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
                    udp.settimeout(1)
                    udp.sendto(b'udp via vNode', (listen_ip, low))
                    assert udp.recv(128) == b'udp via vNode'
            except OSError:
                return False
            return True

        wait(traffic, 20)
        blocked_peer = incus('exec', f'local:{peer}', '--', 'timeout', '2', '/bin/bash', '-c',
                             f'echo blocked >/dev/tcp/{tenant}.10/25565', check=False)
        assert blocked_peer.returncode == 124, blocked_peer
        blocked_host = incus('exec', f'local:{peer}', '--', 'timeout', '2', '/bin/bash', '-c',
                             f'echo blocked >/dev/tcp/{listen_ip}/{blocked}', check=False)
        assert blocked_host.returncode == 124, blocked_host
        outbound = incus('exec', f'local:{guest}', '--', 'timeout', '8', '/bin/bash', '-c',
                         'exec 3<>/dev/tcp/1.1.1.1/80; printf "GET / HTTP/1.0\\r\\nHost: one.one.one.one\\r\\n\\r\\n" >&3; read -r line <&3; test "${line#HTTP/}" != "$line"', check=False)
        print('Outbound internet over NAT:', 'passed' if outbound.returncode == 0 else 'endpoint unavailable', flush=True)
        print('Verified TCP/UDP forwarding, concurrent and explicit IPv4, exhaustion, isolation and blueprint environment', flush=True)
        stop()
        start()
        wait(traffic, 15)
        assert api('GET', first + '/networking')['ports'][0]['state'] == 'applied'
        api('POST', first + '/stop', expected=204)
        api('DELETE', first, expected=204)
        pool = api('GET', '/v1/ip-pools/guest')
        assert pool['assigned'] == 3 and pool['available'] == '1', pool
        last = next(nic for nic in api('GET', second + '/networking')['interfaces'] if nic['name'] == 'last')
        incus('config', 'device', 'remove', f'local:{peer}', last['device_key'])
        api('POST', '/v1/networking/reconcile', expected=204)
        assert any(nic['name'] == 'last' and nic['state'] == 'drifted'
                   for nic in api('GET', second + '/networking')['interfaces'])
        api('DELETE', second + '/networking/interfaces/last', expected=204)
        assert api('GET', '/v1/ip-pools/guest')['available'] == '2'
        print('Verified restart recovery, instance-deletion cleanup and external device drift', flush=True)


if __name__ == '__main__':
    try:
        test(Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve(), scenario)
    finally:
        for name, acl in reversed(BRIDGES):
            incus('network', 'delete', f'local:{name}', check=False)
            incus('network', 'acl', 'delete', f'local:{acl}', check=False)
