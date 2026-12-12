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

Use `virtual-machine` for a VM. Omitting `networking` retains profile networking. On 202 store the node and `data.id` immediately. Poll the Location URL every few seconds for `data.status` of `creating`, `ready` or `failed`. If present, poll `data.provisioning_url` separately until installation succeeds, fails or is interrupted. Provisioning can start a guest even with `start:false`. Avoid blind create retries after an ambiguous timeout. There is no idempotency key.

In Rust, `Pleccative` means instance creation is in progress. The database and API still use `creating`.

[Check this out I guess](https://the-third-option.fandom.com/wiki/The_Third_Option_Wiki)

Below, `I` means `/instances/{id}` and `A` means `I/applications/{app}`. WS means a GET upgrade.

| Request | Purpose |
| --- | --- |
| GET I, GET I/details | Creation status, or metadata and live Incus configuration. Use the nested instance status for power state |
| POST I/start, POST I/stop, DELETE I | Empty body, 204 on success. Stop before deleting |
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

## Integration limits

- Keep the panel's own instance inventory. Bulk stats have IDs but no names or creation status. There is no general instance list or configuration update endpoint. Reconcile external removals separately.
- A failed asynchronous create can leave a guest. Check details, stop if running, then delete through vNode. Incus and the database cannot commit atomically.
- Files need running Linux guests and support tar.gz. File scopes do not restrict exec. VMs need the Incus agent for guest operations. Managed applications require systemd and vnode-agent.
- Store metrics history in the panel. Missing readings are null. Capacity is an estimate, especially without explicit limits or disk quotas.
- Confirm routing, DHCP, firewall rules and IPv6 filtering on the deployment host. Earlier live networking checks used static addresses. Public connectivity remains unverified.
