"""Opt-in resource resize smoke test with disposable Debian container and KVM guest."""
import sys
from pathlib import Path

from incus_consoles import incus, test, wait


def scenario(api, instance, start, stop, port, token):
    def details():
        return api('GET', route + '/details')['instance']

    limits = {'limits.cpu': '1', 'limits.memory': '768MiB', 'user.note': 'keep'}
    route, guest = instance(config=limits)
    path = route + '/resources'
    api('PATCH', path, {'cpu': 2}, expected=401, auth=False)
    api('PATCH', '/v1/instances/missing/resources', {'cpu': 2}, expected=404)
    for invalid in [{}, {'cpu': 0}, {'cpu': 1.5}, {'memory_mib': -1}, {'disk_mib': 0},
                    {'cpu': 2, 'memory_mib': None}, {'memory_mib': 2**50}, {'limits.cpu': '2'}]:
        api('PATCH', path, invalid, expected=400)
    api('PATCH', path, {'disk_mib': 12288, 'cpu': 2}, expected=409)
    before = details()
    assert before['config']['limits.cpu'] == '1'
    api('PATCH', path, {'cpu': 2}, expected=204)
    assert details()['config']['limits.memory'] == '768MiB'
    api('PATCH', path, {'memory_mib': 1024}, expected=204)
    after = details()
    assert after['status'] == 'Running' and after['devices'] == before['devices']
    assert after['config']['limits.cpu'] == '2' and after['config']['user.note'] == 'keep'
    assert after['config']['limits.memory'] == '1024MiB'
    assert incus('exec', guest, '--', 'cat', '/sys/fs/cgroup/memory.max').stdout.strip() == str(1024 << 20)
    print('Container live resize, cgroup, authentication and validation passed', flush=True)

    route, guest = instance(kind='virtual-machine', disk_size='12GiB', config=limits)
    path = route + '/resources'
    before = details()
    api('PATCH', path, {'disk_mib': 12288}, expected=204)
    api('PATCH', path, {'disk_mib': 8192, 'cpu': 2}, expected=409)
    assert details()['config']['limits.cpu'] == '1'
    api('PATCH', path, {'disk_mib': 13312}, expected=204)
    after = details()
    assert after['status'] == 'Running'
    assert after['devices']['root']['size'] == '13312MiB'
    assert after['devices']['eth0'] == before['devices']['eth0']
    assert after['config']['user.note'] == 'keep'
    print('VM disk configuration and shrink rejection passed', flush=True)
    # The disconnected image can still be waiting for network setup at shutdown.
    incus('exec', guest, '--', 'systemctl', 'poweroff', '--no-block', check=False)
    wait(lambda: details()['status'] == 'Stopped', 100)
    api('PATCH', path, {'cpu': 2, 'memory_mib': 1024, 'disk_mib': 14336}, expected=204)
    after = details()
    assert after['status'] == 'Stopped'
    assert after['config']['limits.cpu'] == '2' and after['config']['limits.memory'] == '1024MiB'
    assert after['devices']['root']['size'] == '14336MiB'
    api('POST', route + '/start', expected=204)
    wait(lambda: str(14336 << 20) in incus('exec', guest, '--', 'lsblk', '-bdno', 'SIZE',
                                          check=False).stdout.split(), 75)
    print('Stopped VM combined resize and guest block size passed', flush=True)


if __name__ == '__main__':
    test(Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/vnode').resolve(), scenario)
