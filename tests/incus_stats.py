"""Opt-in smoke test using disposable Debian guests, KVM and a temporary pool."""
import json
import os
import sys
from pathlib import Path

from incus_consoles import incus, test, wait, websocket


def frame(ws):
    opcode, data = ws.receive()
    assert opcode == 1
    response = json.loads(data)
    assert response['status'] == 200
    return response['data']


def scenario(api, instance, start, stop, port, token):
    for path in ['/v1/host/stats', '/v1/instances/stats', '/v1/instances/missing/stats']:
        api('GET', path, expected=401, auth=False)
    with websocket(port, '/v1/stats/ws') as ws:
        assert ws.status == 401
    guests = [instance(kind=kind, disk_size='12GiB' if kind == 'virtual-machine' else None,
                       config={'limits.cpu': '1', 'limits.memory': '768MiB'})
              for kind in ('container', 'virtual-machine')]
    ids = [route.split('/')[-1] for route, _ in guests]
    with websocket(port, '/v1/stats/ws', token) as a, websocket(port, '/v1/stats/ws', token) as b:
        first = frame(a)
        assert first == frame(b)
        assert first['instances'] == api('GET', '/v1/instances/stats')['instances']
        assert first['host'] == api('GET', '/v1/host/stats')['host']
        assert set(first['instances']) == set(ids)
        api('GET', '/v1/instances/missing/stats', expected=404)
        assert first['instances'][ids[1]]['disk_limit_bytes'] == 12 << 30
        for route, guest in guests:
            incus('exec', 'local:' + guest, '--', 'bash', '-ec',
                  'echo traffic >/dev/udp/127.0.0.1/49111; '
                  'dd if=/dev/zero of=/root/testfile bs=1M count=8 conv=fsync; sha256sum /root/testfile')
        live = frame(a)
        assert live == frame(b)
        for identifier in ids:
            assert live['instances'][identifier]['network']['lo']['received_bytes_per_second'] > 0
        print(json.dumps(live['instances']), flush=True)
        host = live['host']
        assert host['instances']['total'] == host['instances']['running'] == 2
        assert host['instances']['allocated']['memory_bytes'] == 1536 << 20
        assert host['instances']['allocated']['cpu_cores'] == 2
        assert 0 <= host['cpu']['utilization_percent'] <= 100
        assert host['memory']['total_bytes'] > 0 and host['storage']['total_bytes'] > 0
        assert host['network']['lo']['received_bytes_per_second'] > 0
        for route, _ in guests:
            record = api('GET', route + '/stats')['instance']
            assert record['cpu_percent'] >= 0 and record['uptime_seconds'] >= 0
            assert record['memory_used_bytes'] > 0
            assert record['network']['lo']['received_bytes_per_second'] >= 0
        for _ in range(12):
            data = frame(a)['instances']
            if (all(item['disk_io'] for item in data.values()) and data[ids[1]]['disk_used_bytes']
                    and any((io['written_bytes_total'] or 0) >= 8 << 20
                            for io in data[ids[1]]['disk_io'].values())):
                break
        else:
            raise AssertionError(data)
        print('Shared frames, host, container and VM metrics verified', flush=True)
    for route, _ in guests:
        api('POST', route + '/stop', expected=204)
    wait(lambda: api('GET', '/v1/host/stats')['host']['instances']['running'] == 0)
    for item in api('GET', '/v1/instances/stats')['instances'].values():
        assert item['status'] == 'Stopped' and item['cpu_percent'] is None
        assert item['memory_limit_bytes'] == 768 << 20
    print('Stopped guests retain limits and clear live readings', flush=True)


if __name__ == '__main__':
    os.environ['VNODE_STATS_INTERVAL_SECONDS'] = '1'
    test(Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve(), scenario)
