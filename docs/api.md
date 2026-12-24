# vNode panel API

The default base is `http://127.0.0.1:22014/v1`. Only `GET /` outside this base is public. It checks HTTP liveness. Send `Authorization: Bearer <API_TOKEN>` on every v1 request and WebSocket upgrade. Use TLS termination or an encrypted private network. Keep the node token in the panel backend. It grants full administration, including guest exec, raw Incus configuration and installation scripts. Enforce tenant authorization and allowlist customer inputs in the panel.

Send JSON unless noted. Typical success is `{"status":200,"code":"(๑>◡<๑)","data":{...}}`. Use HTTP status for control flow. Data and error messages are optional. Allow empty 204 responses and plain-text framework validation errors. Expect 401 for invalid auth, 404 for missing resources and 409 for conflicting state.

## Instance lifecycle

Create with `POST /instances`. Example for an isolated guest without NICs:

```json
{
  "name": "demo", "type": "container", "start": false, "networking": {},
  "source": {
    "type": "image", "alias": "debian/13", "server": "https://images.linuxcontainers.org",
    "protocol": "simplestreams", "mode": "pull", "certificate": "", "allow_inconsistent": false
  },
  "config": {"limits.cpu": "1", "limits.memory": "768MiB"}
}
```

Use `virtual-machine` for a VM. Omitting `networking` retains profile networking. Use `"networking":{"automatic":true}` for a managed private NIC or `"networking":{"ports":[{"name":"minecraft","guest_port":25565,"public_port":25566,"protocol":"tcp"}]}` for [automatic forwarding](networking.md#automatic-networking). A busy direct port returns 409. On 202 store the node and `data.id` immediately. Poll the Location URL every few seconds for `data.status` of `creating`, `ready` or `failed`. If present, poll `data.provisioning_url` separately until installation succeeds, fails or is interrupted. Provisioning can start a guest even with `start:false`. Avoid blind create retries after an ambiguous timeout. There is no idempotency key.

In Rust, `Pleccative` means instance creation is in progress. The database and API still use `creating`.

[Check this out I guess](https://the-third-option.fandom.com/wiki/The_Third_Option_Wiki)

Below, `I` means `/instances/{id}` and `A` means `I/applications/{app}`. WS means a GET upgrade.

| Request | Purpose |
| --- | --- |
| GET I, GET I/details | Creation status, or metadata and live Incus configuration. Use the nested instance status for power state |
| PATCH I/resources | [Change CPU, memory and root disk limits](#resource-limits). Returns 204 |
| POST I/start, POST I/stop, DELETE I | Empty body, 204 on success. Stop before deleting |
| GET, POST I/backups | [List slots or start a file backup](backups.md). |
| POST I/backups/slots, PUT or DELETE I/backups/slots/{slot} | Configure storage and size limits on empty slots. |
| GET I/backups/{key}/download, POST I/backups/{key}/restore, DELETE I/backups/{key} | Stream an archive, restore to a fresh folder or free the slot. |
| POST I/force-stop | Empty body. Force power off through Incus without waiting for the guest OS. Returns 204 on success, including when already stopped. Unsaved data can be lost and ephemeral guests are deleted on stop. |
| GET I/provisioning, POST I/reinstall | [Blueprint installation](blueprints.md). Empty reinstall reuses instructions, or send `{"provisioning":{...}}` |
| POST I/exec | `{"command":["id"]}` returns exit code, stdout, stderr and truncation flag |
| WS I/terminal?cols=80&rows=24, WS I/logs?path=/var/log/example.log&lines=100 | Interactive shell and log tail. See [console frames](consoles.md) |
| GET or DELETE I/agent, POST I/agent/{change} | Health, removal or install, repair, update |
| GET or POST I/applications, GET, PUT or DELETE A | List, register, inspect, replace or remove [managed applications](consoles.md) |
| POST A/{action}, WS A/console | Start, stop, restart or kill, and attach to the persistent console |
| GET or POST I/files | List with `?path=/` or submit a [file action](files.md). Long operations stream NDJSON. Require a final complete frame |
| PUT I/files/upload, GET I/files/download, GET or PUT I/files/text | Supply `?path=/file`. Stream binary transfers or use JSON `{"text":"..."}` |
| GET /host/stats, GET /instances/stats, GET I/stats, WS /stats/ws | [Host, bulk, individual and live metrics](stats.md). Bulk results are keyed by vNode ID |
| GET or POST /networks, /ip-pools, /port-pools | Discover or create [networks and pools](networking.md). Append `/{name}` for GET, PUT or DELETE |
| GET /networking/capacity, POST /networking/reconcile | Allocation capacity and reconciliation |
| GET I/networking, POST I/networking/interfaces or I/networking/ports | Inspect allocations, attach a NIC or add a forward. DELETE the corresponding collection path with `/{name}` appended to release |

## Resource limits

Send an authenticated `PATCH /v1/instances/{id}/resources` with at least one positive integer. Omitted fields keep their current values. CPU is a core count (vCPUs for VMs). Memory and root disk size are absolute limits in MiB, not increments.

```json
{"cpu": 4, "memory_mib": 8192, "disk_mib": 20480}
```

The example requests 4 CPUs, 8 GiB of RAM and a 20 GiB root disk. Setting CPU replaces any existing CPU pinning. Changing RAM does not change application settings such as the Java heap. Lowering a running guest's memory limit can cause out-of-memory kills.

vNode submits one conditional Incus update without automatically stopping or restarting the guest. The update requires a known configured root size for disk changes. Equal disk sizes are a no-op. A smaller or unknown root size rejects the entire request before any update. Resizing depends on the storage driver and quota support.

On Incus 6.0.4 a running VM cannot increase RAM above its boot-time limit. A VM may also keep seeing the old disk capacity until a full stop and start, even after Incus accepts the new size. Check the block device inside the guest. Guest partitions and filesystems may need separate expansion.

- `204` means Incus accepted the configuration. Read `GET /v1/instances/{id}/details` for current expanded configuration and devices.
- `400` covers invalid fields, nulls, non-integers, zero, overflow and empty patches.
- `409` covers unsafe disk changes, conflicting operations and concurrent edits. Check current details before retrying.
- If live changes fail, check guest and pool support and consider a planned stop. After a timeout or backend error, refresh details before retrying.

## Integration limits

- Keep the panel's own instance inventory. Bulk stats have IDs but no names or creation status. There is no general instance list or configuration update endpoint. Reconcile external removals separately.
- A failed asynchronous create can leave a guest. Check details, stop if running, then delete through vNode. Incus and the database cannot commit atomically.
- Files need running Linux guests and support tar.gz. File scopes do not restrict exec. VMs need the Incus agent for guest operations. Managed applications require systemd and vnode-agent.
- Store metrics history in the panel. Missing readings are null. Capacity is an estimate, especially without explicit limits or disk quotas.
- Confirm routing, DHCP, firewall rules and IPv6 filtering on the deployment host. Earlier live networking checks used static addresses. Public connectivity remains unverified.
