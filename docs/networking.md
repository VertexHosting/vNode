# vNode networking

vNode registers bridge networks, assigns static addresses from administrator-supplied pools, and publishes shared-IP TCP and UDP allocations through Incus NAT proxy devices. Network and allocation endpoints require the existing bearer token.

## Automatic networking

At startup vNode creates or reuses its own persistent IPv4 NAT bridge and IP pool, both named `vnodebr0`. Set `VNODE_DEFAULT_BRIDGE` to choose another name or an empty string to disable automatic setup. vNode tries private /20 subnets in 10.0.0.0/8, checks host routes and Incus networks, and keeps DHCP and static allocations separate. If the database is new and the configured bridge exists, vNode verifies the ownership marker and isolation ACL of a previously created vNode bridge. After verification vNode restores full management without rewriting the existing settings or ACL. This also upgrades previously read-only registrations on startup. Normal dependency checks still apply to edits and deletion.

For an administrator-managed bridge without a vNode marker, explicitly set `VNODE_DEFAULT_BRIDGE` to opt in to its existing firewall policy. The administrator must provide isolation and management-address protection. By default guest allocations work but bridge configuration and deletion remain read-only.

Set `VNODE_NETWORK_TAKE_OWNERSHIP=true` to transfer the selected external bridge to vNode at startup. This affects only the configured default bridge, including an existing read-only registration. It adds a persistent ownership marker and a vNode isolation ACL, which can restrict traffic for existing guests. Existing ACL policies are never replaced. Remove the flag after a successful transfer to avoid claiming another bridge later. Turning it off does not undo ownership. Remove dependent pools, interfaces and other attachments before deleting a managed bridge.

Automatic adoption requires a native Incus-managed bridge without an external uplink, private IPv4 NAT, DHCP and explicit DHCP ranges leaving room for static reservations. The standard /20 keeps its original pool boundaries. Other layouts use the largest contiguous range outside DHCP, the gateway and network/broadcast addresses. Keep that range dedicated to vNode. Leases and Incus static addresses are checked before allocation. Run only one active allocator per bridge. Adoption does not import instance records or restore port claims from a lost database.

Setup failures are logged and leave the other networking modes available.

The panel resolves the blueprint's guest port and protocol, chooses a public port, and includes this field in `POST /v1/instances`.

```json
{
  "networking": {
    "ports": [
      {"name":"minecraft","guest_port":25565,"public_port":25566,"protocol":"tcp"}
    ]
  }
}
```

With no explicit interfaces, a nonempty ports list requests a managed eth0 with a static DHCP reservation. For private networking with the option to add ports later, send `"networking":{"automatic":true}`. An empty networking object still disables networking. Omitting networking retains the Incus profile, whose NICs cannot be used for managed forwarding.

Direct allocations require one explicit nonzero public port, guest port and protocol (`tcp` or `udp`). Set `VNODE_PORT_LISTEN_ADDRESS` to a local unicast IPv4 address on multi-homed or VPN hosts. The default uses the kernel's source address for an IPv4 route to 1.1.1.1. Existing forwards keep their original address. Behind a router, use the host LAN address here and configure upstream NAT separately.

A direct port does not need a port pool. Host listeners, Incus forwards, other vNode allocations, pending direct requests and ranges covered by named pools return 409 on conflict. Use the named pool for ports inside its range. TCP and UDP are independent. Creation checks availability before returning 202 and again when applying the plan. A host process can still take a socket in between. Poll creation and inspect `GET /v1/instances/{id}/networking` for the final outcome.

To add a port later, POST the single object from the ports array to `/v1/instances/{id}/networking/ports` (201). The interface defaults to eth0. DELETE `/v1/instances/{id}/networking/ports/minecraft` releases it (204). Deleting the instance releases its allocations.

### Startup connectivity check

Startup runs the guest probe immediately after connecting to Incus, before opening the database. If the bridge or storage pool is missing, the check runs once after setup instead. Manual `vnode doctor` checks the existing bridge without creating permanent networking resources. Before the first startup it reports a missing bridge and skips the guest test. An empty `VNODE_DEFAULT_BRIDGE` disables the probe. `VNODE_DOCTOR=false` skips all automatic startup checks and leaves the manual command available.

Doctor requests a disposable, unprivileged Debian 13 container from the Incus image server using the configured storage pool. Incus may download and cache the image. The probe has one CPU, 256 MiB RAM, no inherited profiles and one protected NIC. It checks for a DHCP address and default IPv4 route for up to ten seconds, then tries to resolve `deb.debian.org` and connect to `1.1.1.1:443` independently. No application data is sent over that TCP connection. The test uses the bridge's dynamic DHCP range. It does not check individual static reservations, inbound public ports, TLS or application health.

Guest checks are advisory. A blocked endpoint or a slow boot can cause a warning even on a working network. On connectivity failures doctor looks for UFW and firewalld and prints troubleshooting suggestions. Review any suggested uplink against your VPN and routing policy. The probe never changes host firewall rules.

The probe allows 50 seconds for creation and checks plus ten seconds for cleanup. It only removes its own marked ephemeral guest. If interrupted or if Incus finishes a timed-out create late, inspect `incus list vnode-doctor-` for leftover probes. A late creation remains stopped. Resolve any host policy issues before provisioning applications.

### Host firewall

vNode leaves host firewall policy alone. If UFW denies incoming and routed traffic, allow DHCP and DNS from the bridge, guest egress and the specific forwarded traffic you intend to expose. For example, with the default bridge, an uplink named enp0s31f6 and a Minecraft guest, substitute the guest's assigned IPv4 address from the networking response for GUEST_IP. UFW sees the translated guest port.

```bash
ufw allow in on vnodebr0 proto udp to any port 67
ufw allow in on vnodebr0 proto udp to any port 53
ufw allow in on vnodebr0 proto tcp to any port 53
ufw route allow in on vnodebr0 out on enp0s31f6
ufw route allow in on enp0s31f6 out on vnodebr0 proto tcp to GUEST_IP port 25565
```

Review policy before applying these rules. Remove guest-specific rules when releasing the IP. Run `python3 tests/incus_automatic.py` after a workspace build to check direct requests and forwarding on disposable bridges. The test reports if it had to use a static address because DHCP failed.

## Which mode to use

| Mode | Configuration |
| --- | --- |
| Private NAT | Create a bridge with NAT enabled. Attach a protected interface. Incus can supply DHCP addresses or use vNode's static reservations. |
| Shared public IP | Register a port pool for an address explicitly configured on the host. Attach a static guest address on the pool's bridge and allocate public ports to that interface. |
| Dedicated IPv4 or IPv6 | Create a bridge subnet with NAT disabled for that family and register an IP pool with public set to true. Route that subnet from the upstream network to the Incus host. |
| No interfaces | Pass an empty networking object when creating an instance. Legacy instance requests keep their existing Incus profile behavior. |
| Private without published ports | Attach managed interfaces without creating port allocations. |

A managed Linux bridge is a separate interface. vNode never enslaves a host uplink, configures a public host address, changes the host's default route, or installs a separate firewall. Set up upstream routing, routing permissions on the host, firewall ingress and service reservations before publishing public addresses. If the ISP or upstream router uses NAT, configure any upstream port forwarding separately. IPv6 guests need a DHCPv6 client for stateful DHCP or manually configured addresses when DHCP is off. Multiple interfaces can introduce competing guest default routes, which guest configuration controls.

Existing Incus networks appear in discovery. Their configuration and ACLs stay under the existing administrator's control. Managed interfaces and pools use bridges created or adopted by vNode.

## API

All paths below start with /v1. Create and attach endpoints return 201 only after the relevant resource is accepted by Incus. Instance creation retains its asynchronous 202 response.

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | /networks | Discover Incus networks or create a managed bridge |
| GET, PUT, DELETE | /networks/{name} | Inspect, update or delete an owned bridge |
| GET, POST | /ip-pools | List or register IPv4/IPv6 ranges |
| GET, PUT, DELETE | /ip-pools/{name} | Inspect capacity, update or remove an unused pool |
| GET, POST | /port-pools | List or register TCP/UDP ranges |
| GET, PUT, DELETE | /port-pools/{name} | Inspect or update ranges, or delete an unused pool |
| GET | /networking/capacity | Current address and port availability |
| POST | /networking/reconcile | Run a reconciliation pass immediately |
| GET | /instances/{id}/networking | Desired allocations and actual Incus network devices |
| POST | /instances/{id}/networking/interfaces | Attach a NIC and optionally allocate an IPv4 and IPv6 address |
| DELETE | /instances/{id}/networking/interfaces/{name} | Detach the NIC and release its addresses |
| POST | /instances/{id}/networking/ports | Add a single port or contiguous port range |
| DELETE | /instances/{id}/networking/ports/{name} | Remove the forward and release its ports |

Create a bridge with POST /networks. Omitting ipv4 selects an Incus-managed NAT subnet automatically. Set ipv4 or ipv6 to null to disable a family.

    {
      "name": "tenantbr0",
      "description": "Managed tenant bridge",
      "ipv4": {"address": "10.44.0.1/24", "nat": true, "dhcp": true,
               "dhcp_ranges": ["10.44.0.100-10.44.0.199"]},
      "ipv6": null,
      "dns_domain": "tenant.example",
      "dns_mode": "managed",
      "blocked_destinations": ["198.51.100.0/24"]
    }

IPv4 and IPv6 support explicit CIDRs or auto. Explicit subnets are checked against host routes and other Incus networks. Enabled DHCPv6 is stateful. Set dns_mode to managed, dynamic or none. Incus 6.0.4 requires none to attach multiple NICs from the same instance to one bridge. Optional dns_nameservers are advertised to the guest. For IPAM, configure DHCP ranges disjoint from the address pool, or disable DHCP. The gateway, subnet address, IPv4 broadcast, local host addresses, existing static reservations and known leases are unavailable automatically. Example POST /ip-pools:

    {"name": "guest-v4", "network": "tenantbr0",
     "addresses": ["10.44.0.16/28", "10.44.0.45"],
     "reserved": ["10.44.0.17", "10.44.0.30-10.44.0.31"]}

Use single addresses, CIDRs or START-END ranges. Each pool uses one address family. IPv6 is allocated with interval arithmetic. Address capacity is returned as a decimal string to preserve large IPv6 counts.

Example POST /port-pools. Replace the documentation address with an actual locally configured address. A separate pool may use UDP on the same address and ports.

    {"name": "shared-tcp", "network": "tenantbr0", "protocol": "tcp",
     "listen_address": "192.0.2.10", "ports": [{"start": 25000, "end": 25100}],
     "reserved": [{"start": 25035, "end": 25039}]}

Use PUT /port-pools/{name} with the complete configuration to expand or narrow the ranges and change reservations. The response includes the assigned port count in `assigned` and the ranges in `assigned_ports`. Keep every assigned or pending requested port in the pool and outside reservations. An edit leaves existing forwards intact. Release all assignments before changing the bridge, listen address or protocol, or deleting a pool.

When creating an instance, include this optional networking object alongside its normal image, instance type and provisioning fields. The panel chooses networks, pools, and any requested concrete addresses. An explicit address or port is optional. The same interface and port objects can be posted after creation.

    {
      "networking": {
        "interfaces": [
          {"name": "eth0", "network": "tenantbr0", "ipv4": {"pool": "guest-v4"}}
        ],
        "ports": [
          {"name": "minecraft", "pool": "shared-tcp", "interface": "eth0",
           "guest_port": 25565, "public_port": 25000, "count": 1}
        ]
      }
    }

For a range, count maps consecutive public ports to consecutive guest ports. A port may optionally specify target_address, which must be an address allocated to the selected interface. Remove dependent forwards before detaching an interface.

## Blueprints and applications

VBP already has named TCP and UDP entries under network.ports. The port field is the default guest port. The panel reads those declarations and submits resolved interfaces and ports as the instance's networking object. vNode does not read the package archive.

Provisioning waits for networking before running the installer. Both the installer and the managed app receive variables such as:

| Variable | Example value |
| --- | --- |
| VNODE_INTERFACE_ETH0_IPV4 | 10.44.0.16 |
| VNODE_INTERFACE_ETH0_IPV6 | 2001:db8:200::16 |
| VNODE_PORT_MINECRAFT | 25000 |
| VNODE_PORT_MINECRAFT_END | 25000 |
| VNODE_PORT_MINECRAFT_IP | 192.0.2.10 |
| VNODE_PORT_MINECRAFT_TARGET | 25565 |
| VNODE_PORT_MINECRAFT_TARGET_END | 25565 |
| VNODE_PORT_MINECRAFT_TARGET_IP | 10.44.0.16 |
| VNODE_PORT_MINECRAFT_PROTOCOL | tcp |

Names are uppercased with hyphens mapped to underscores. Variables describe verified static allocations, so dynamic DHCP addresses are not injected. Restart an app to refresh its environment after a networking change.

## Ownership and security

Turso stores desired bridges, pools, creation plans and device assignments in network_entries. network_claims reserves each address and each public address/protocol/port combination with a primary key. Reservations and their parent record are written atomically. Incus is authoritative for networking, so vNode keeps pending operations distinct from applied devices. A creation plan is attached to the instance record before submitting creation to Incus. An invalid plan leaves a failed creation status with details in the instance networking view. Earlier assignments remain visible until you release them or delete the failed instance.

vNode rechecks ownership, completes pending operations and releases confirmed orphaned allocations during reconciliation. It flags unexpected device changes as drift and avoids replacing unrelated devices or discovering a bridge as owned. Releasing a changed device requires an administrator to inspect and remove or restore the conflicting native configuration first. Deleting a vNode instance removes its Incus devices and cascades its DB claims. An Incus host can recover the same proxy devices on boot. A paused or stopped instance may have applied Incus configuration without accepting live traffic.

Managed NICs enable IPv4 and MAC filtering and Linux bridge port isolation. On Incus 6.0.4, IPv6-enabled bridges require the host administrator to enable IPv6 bridge netfilter before attaching a protected IPv6 NIC. Without it, vNode refuses the attachment. Incus disables host IPv6 on IPv4-only bridges. Native Incus ACLs block outbound access to host addresses known when the bridge was created, common private and link-local management ranges, and administrator-specified block ranges. Incus's baseline DHCP, DNS and related network service rules still apply. Existing public/routed networks and privileged profiles remain host administrator choices. Use structured networking when an instance needs this isolation policy. The legacy instance creation API is a trusted administrator entry point. Global host or management addresses that change later must be covered by administrator-configured ranges or firewall policy.

Port capacity excludes reservations, incumbent Incus proxy/forward configurations, and sockets the node cannot bind. The host socket check is a point-in-time check and Incus NAT does not acquire a host listener. Keep assigned ports reserved for vNode in your host service configuration, especially across a reboot. There is one vNode process per node database.

## Verification

    cargo build --workspace
    python3 -B tests/incus_networking.py
    python3 -B tests/incus_networking_vm.py

The smoke test creates disposable, explicitly named managed bridges and guests. It uses a static echo helper to exercise traffic without installing guest packages. The VM test requires KVM and an Incus VM image. Use your host’s firewall policy to allow DHCP/DNS and any intended forwarding on the new bridges. Public routing and guest OS configuration depend on the deployment.

- [Incus 6.0.4 bridge settings](https://raw.githubusercontent.com/lxc/incus/v6.0.4/doc/reference/network_bridge.md)
- [Incus network ACLs](https://linuxcontainers.org/incus/docs/main/howto/network_acls/)
- [Incus NAT proxy devices](https://linuxcontainers.org/incus/docs/main/reference/devices_proxy/)

## MTU and VPNs

New bridges use the lowest usable IPv4 or IPv6 outbound MTU, capped at 1500 bytes. Set `INCUS_NETWORK_MTU=1420` in the node environment to choose an explicit value (1280–65535 bytes). Restart vNode after changing the setting. Existing bridge MTUs survive settings updates.

Detection uses local `ip -j route get` lookups for 1.1.1.1 and 2606:4700:4700::1111 and reads the selected interfaces from sysfs. No packets go to those destinations. These routes approximate general internet traffic. Split tunnels, source-based rules and forwarded traffic can use different paths. If no usable route is available and no override is set, Incus keeps its defaults. Run `vnode doctor` to check the target and see warnings for oversized Incus-managed bridges.

Incus 6.0 rejects a device MTU alongside a managed network reference. For a guest using only the default profile with one inherited, named network or bridged NIC and no explicit device MTU, vNode tries to lower the guest link when the target is below 1500. This runs on creation of a running instance, on vNode power-on and after guest readiness before blueprint installation. It requires working Incus exec, /bin/sh, cat, sysfs and ip inside the guest. Failure logs a warning. A VM agent may still be starting at power-on.

This change is runtime-only. Guest network managers and reboots outside vNode can reset it. Custom profiles, multi-NIC configurations, explicit local devices and running guests at service startup are left alone. No shared profile, existing bridge, host firewall or VPN configuration is changed.
