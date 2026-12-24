# Resource monitoring

Send `Authorization: Bearer <API_TOKEN>` on every request, including the WebSocket handshake. Use TLS or a private encrypted connection. All endpoints share one in-memory sample on this node. Only the panel should store history.

| Request | Successful response under `data` |
| --- | --- |
| `GET /v1/host/stats` | `sampled_at_ms`, `host` |
| `GET /v1/instances/stats` | `sampled_at_ms`, `instances` keyed by vNode ID |
| `GET /v1/instances/{id}/stats` | `sampled_at_ms`, `id`, `instance` |
| WebSocket `/v1/stats/ws` | `sampled_at_ms`, `host`, `instances` in every text frame |

For example, with HTTPie and the API address in `VNODE_URL`:

```sh
http GET "$VNODE_URL/v1/host/stats" "Authorization:Bearer $API_TOKEN"
http GET "$VNODE_URL/v1/instances/stats" "Authorization:Bearer $API_TOKEN"
http GET "$VNODE_URL/v1/instances/$ID/stats" "Authorization:Bearer $API_TOKEN"
```

HTTP and WebSocket JSON use the same envelope. A bulk result for an empty inventory looks like this.

```json
{"status":200,"code":"(๑>◡<๑)","data":{"sampled_at_ms":1797033600000,"instances":{}}}
```

HTTP errors use the usual kaomoji codes. Missing or invalid authentication returns 401. An unknown ID in the latest inventory returns 404. If inventory or Incus states fail, instance HTTP routes return 503. Host data remains available and both `host.instances` and `host.provisioning` are null. In this case WebSocket frames carry `instances: null` and recover automatically on a successful sample. A vNode record without an Incus counterpart has null readings, including status.

## Timing and streaming

Set `VNODE_STATS_INTERVAL_SECONDS=5` (default) to a positive whole number of seconds and restart vNode. The first request starts sampling. A fresh snapshot is reused. When idle, sampling pauses until the next request. Collection runs serially with the configured delay between rounds. Each round uses one [recursive Incus request](https://linuxcontainers.org/incus/docs/main/rest-api/#recursion) for instance states and configuration, one resources request for the configured pool and one database inventory query. Disk data comes from the built-in [Incus metrics API](https://linuxcontainers.org/incus/docs/main/metrics/) over the same Unix socket. It requires no external collector. vNode fetches this data at most once every eight seconds to match the [Incus 6.0.4 cache](https://raw.githubusercontent.com/lxc/incus/v6.0.4/cmd/incusd/api_metrics.go). Disk values can lag, including after a restart.

Upgrade with a standard RFC 6455 GET. A successful handshake returns 101. No subprotocol or subscription message is needed. The server sends a complete JSON text frame as soon as a sample is available, then a new one each round. Ping, pong and close are supported. Client data frames end the stream. Slow clients can skip intermediate frames and a send blocked for ten seconds ends the connection. Reconnect for the latest snapshot. There is no replay.

`sampled_at_ms` is Unix time in milliseconds at collection, not an individual device timestamp. Rates use monotonic elapsed time between samples, which can include a pause in polling. A missing reading is null. A measured zero is 0. First readings, restarted guests and counters that move backwards have null rates until a comparable pair exists. All sizes and byte totals are bytes. Store large cumulative integers with 64-bit precision.

## Host fields

Linux procfs describes the entire host, including non-vNode workloads. Instance totals cover only vNode inventory in the default Incus project.

| Field under `host` | Meaning |
| --- | --- |
| `cpu.model`, `cpu.architecture`, `cpu.physical_cores`, `cpu.logical_cores` | CPU model, build architecture, distinct socket/core pairs when available and online logical processors |
| `cpu.utilization_percent` | Percentage of aggregate CPU ticks spent outside idle and I/O wait, 0 to 100 |
| `memory.total_bytes`, `available_bytes`, `used_bytes` | MemTotal, MemAvailable and their difference |
| `storage.pool`, `total_bytes`, `used_bytes`, `available_bytes` | Configured Incus pool, reported space and remaining space. A plain directory can share its filesystem with other workloads |
| `network` | Traffic by host interface, including bridges, virtual links and loopback |
| `uptime_seconds`, `load_average` | Whole seconds since boot and Linux load averages over 1, 5 and 15 minutes |
| `instances.total`, `running`, `unknown` | Database rows, guests with Running status, rows missing Incus state records |
| `instances.allocated`, `instances.usage` | Known configured limits including stopped guests, and sums of available measurements. Both use `cpu_cores`, `memory_bytes`, `disk_bytes`. Disk totals cover root disks on the configured pool |
| `instances.missing_limits`, `instances.measured` | Counts of missing limits and usable measurements for `cpu`, `memory`, `disk`. Usage is null per resource if no measurements exist |
| `provisioning` | Estimated `cpu_cores`, `memory_bytes`, `disk_bytes` and `limits_complete` |

Provisioning subtracts known limits from logical CPUs, RAM and pool size, flooring at zero. RAM and disk estimates are also capped at currently available space. Treat this as a planning estimate. With `limits_complete=false`, unbounded or unknown guests can consume the apparent headroom. Even complete totals cannot guarantee placement. CPU pin conflicts, system overhead, overcommit, other projects, snapshots and simultaneous provisioning can affect availability.

## vNode load

`GET /v1/host/stats` and the live stream include a nullable `host.load` object.
For example, a host with moderate CPU reservations and higher memory use might report

```json
{ "score": 55, "cpu": 40, "memory": 60, "disk": 30 }
```

All four numbers range from 0 to 100. Lower scores indicate more headroom.
Configured limits include stopped guests. Allocation percentages are capped at 100%.

- CPU uses an exponential moving average of host utilization with a 60-second
  time constant. If the share of logical cores allocated to guests is higher,
  add 25% of the difference. At 12% sustained usage and 100% allocation, CPU
  contributes 34%. The provisioning estimate still subtracts the full core limits.
- Memory and disk each use the higher of actual usage and allocated limits
  as a percentage of host RAM and storage pool capacity, respectively.

The score uses unrounded percentages and rounds the result of
`0.7 × highest + 0.3 × average` to the nearest integer.

The first sample needs a second CPU reading. Missing capacity, incomplete
limits, missing inventory or unknown guest states also yield `load: null`.
Keep these nodes out of automatic placement until a complete reading arrives.
Check resource and network availability for the specific request before
ranking nodes. A load score cannot reserve space or guarantee that a guest fits.
The Linux `load_average` field is independent.

## Container and VM fields

| Field | Meaning |
| --- | --- |
| `kind`, `status`, `uptime_seconds` | Incus type, power state and whole seconds since Incus started the guest |
| `cpu_limit_cores` | Expanded limits.cpu count or distinct pinned CPUs. CPU time allowances and priorities are separate Incus settings |
| `cpu_usage_ns_total`, `cpu_percent` | Cumulative CPU nanoseconds and CPU time delta divided by elapsed time, multiplied by 100. One fully used logical core is 100%, so a guest can exceed 100% |
| `memory_used_bytes`, `memory_limit_bytes` | Incus state memory usage and expanded limits.memory. Percentage limits use host total RAM |
| `disk_pool`, `disk_limit_bytes` | Root device pool and explicit expanded size. Implicit driver defaults are omitted |
| `disk_used_bytes` | Incus root disk usage. If that reading is missing or a running VM reports zero, vNode falls back to root filesystem size minus free space. A zero reading for a container is preserved. Filesystem usage and physical pool consumption may differ |
| `disk_io` | Per-device `read_bytes_total` and `written_bytes_total` cumulative block I/O. Avoid adding partitions to their parent disks |
| `network` | Traffic by guest interface, including loopback |

Both network maps contain cumulative `received_bytes_total` and `transmitted_bytes_total`, plus `received_bytes_per_second` and `transmitted_bytes_per_second` averaged across the sample interval. Counters can reset when an interface or guest restarts. Multiple interfaces can observe the same packets.

Stopped guests retain configuration and any available root disk reading. Live readings are cleared. VM measurements depend on Incus agent support. A plain directory pool without quotas can lack container disk usage. Unsupported or absent limits remain null. Check the counters available on your kernel and storage driver before using these figures for accounting.

## Verification

Run `cargo build -p vnode` then `python3 -B tests/incus_stats.py` on a Linux Incus host with KVM and access to Debian 13 images. The test creates a temporary database, directory pool, container and VM and removes its guests and pool afterwards. It exercises authentication, shared HTTP and WebSocket snapshots, limits, CPU, memory, disk I/O, loopback traffic and stopped guests.
