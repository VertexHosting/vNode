# Instance terminals and application consoles

All routes below are under `/v1` and require `Authorization: Bearer <token>` on the HTTP request or WebSocket upgrade. Browser clients can connect through the panel backend, which can add the bearer header without giving the browser the node token.

## Interactive terminal

`GET /instances/{id}/terminal?cols=80&rows=24` upgrades to a WebSocket. The instance must be running. vNode starts `/bin/sh -l` through Incus interactive exec and uses the PTY provided by Incus. Containers use the Incus PTY directly. VMs need the Incus guest agent and an image that supports interactive exec.

- Binary frames in either direction carry terminal bytes.
- A client text frame of `{"type":"resize","cols":100,"rows":40}` resizes the terminal. Valid sizes are 1–1000 in each dimension.
- Closing the connection closes the Incus control and data sockets. Incus cleans up that shell session.

`POST /instances/{id}/exec` runs a noninteractive command with captured stdout, stderr, exit code and a truncation flag. Send `command` as a string array (64 KiB total). Optional `stdin` supplies up to 512 KiB of UTF-8 text. The entire JSON body must fit in 2 MiB. Optional `timeout_seconds` bounds the wait for a result (1–310 seconds, default 30). A timeout does not guarantee that the guest undid any changes. `/instances/{id}/logs` follows a regular guest log file.

## Managed applications

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/instances/{id}/applications` | List configurations |
| POST | `/instances/{id}/applications` | Save a new configuration and install the agent if it is missing |
| GET | `/instances/{id}/applications/{app}` | Read configuration, process status and exit code |
| PUT | `/instances/{id}/applications/{app}` | Save configuration for the next start or restart |
| POST | `/instances/{id}/applications/{app}/{action}` | `start`, `stop`, `restart` or `kill` |
| DELETE | `/instances/{id}/applications/{app}` | Remove a stopped application's management record and unit |
| GET | `/instances/{id}/applications/{app}/console` | Upgrade to an application console WebSocket |

An application configuration looks like this:

```json
{
  "name": "Game server",
  "user": "minecraft",
  "group": "minecraft",
  "command": "/usr/bin/java",
  "args": ["-jar", "server.jar", "nogui"],
  "working_directory": "/srv/game",
  "environment": {"LANG": "C.UTF-8"},
  "shutdown": {"timeout_seconds": 20, "signal": "term", "stdin": "stop"}
}
```

The command and its arguments go directly to the guest process launcher. `shutdown` defaults to a 15-second grace period and SIGTERM. `signal` can be `term` or `int`. When `stdin` is configured, the runner first sends the line to the application, then systemd applies its signal and kill policy if the app stays up. This can take up to two grace periods. `kill` sends SIGKILL to the application's service.

The application user and group must exist inside the guest. Specify a user alone to use its primary group. Omitting both runs as guest root. With a user configured, the runner uses /usr/bin/getent, rejects UID or GID zero, clears supplementary groups, sets HOME, USER and LOGNAME and prevents privilege gains across exec. Missing accounts fail startup. Grant the account access to the working directory and application files. A configuration update takes effect on the next restart. The runner retains its private stdin socket and console access.

Older agents lacking `supports_run_as` are incompatible even though protocol and package version numbers are unchanged. Use the agent update endpoint before managing those guests.

Each application has its own systemd service. Apps in a running guest survive browser disconnections and vNode restarts. The agent setup service starts when the guest boots. Application services are started through the API. Desired configuration lives in Turso and is reapplied on `start` or `restart`. Application environment variables are part of that configuration, so the node's database and its backups are sensitive.

### Console frames

Application consoles use JSON text frames:

```json
{"type":"status","status":{"state":"running","exit_code":null}}
{"type":"output","stream":"stdout","data":"ready\n"}
{"type":"input","data":"say hello\n"}
```

The first frame is a snapshot of application status. The server follows it with recent output and live updates. Poll the application detail route for subsequent process status changes. Send `input` frames to write bytes to application stdin. Include a newline for line-oriented applications. Input is limited to 8 KiB per frame. Stdout and stderr are tagged separately. Errors use `{"type":"error","message":"..."}`.

Each viewer gets the most recent 200 retained records, followed by new records. Output records are bounded in size and stored by the guest's journal, whose retention controls how far back output survives. Several viewers can attach to one running process. A stalled or disconnected viewer drops its streaming command and releases its Incus sockets. The application remains supervised by systemd.

## Agent setup and recovery

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/instances/{id}/agent` | Installation state, health, version and protocol |
| POST | `/instances/{id}/agent/install` | Install a missing agent or reuse a healthy one |
| POST | `/instances/{id}/agent/repair` | Restore the binary and service from the host artifact |
| POST | `/instances/{id}/agent/update` | Install the current host artifact |
| DELETE | `/instances/{id}/agent` | Remove the agent executable and its setup unit |

Managed applications currently require a Linux guest with systemd, journald, and ordinary system utilities including `flock` and `sha256sum`. The binary must match the guest's CPU and userspace ABI. `cargo build --workspace` builds `vnode-agent` beside `vnode`. The interactive vNode installer copies the companion if supplied, and `VNODE_AGENT_PATH` can select an alternate build. Set `VNODE_AGENT_SHA256` to pin the trusted host artifact to a published checksum. Before activation vNode reads the staged binary back through Incus to verify its checksum, then runs the staged binary in the guest to check its protocol version. These checks do not attest the state of a guest controlled by its root user.

vNode uses Incus exec and file transfer over its local socket to install and maintain the agent. There is no guest network listener or guest credential to configure. The executable and setup unit are separate from application configuration under `/var/lib/vnode-agent/apps` and the customer's working directories. Application management uses on-demand agent commands with bounded input over Incus exec. Inside the guest, application stdin is relayed through a private Unix socket.

Health is checked when managing the agent or an application. A missing agent is installed on application creation or start. An unhealthy or incompatible one requires an explicit repair or update request. These operations are serialized per instance. Updates stage the binary, verify it, replace it atomically, and restore the previous files on activation failure when the guest is reachable. Repeating repair restores interrupted setup. Running application services remain active during normal repair, update and removal. Uninstall leaves application configurations, units, and customer files in place. Reinstall the agent before starting or reconfiguring those units through vNode again.

`vnode-incus` handles the local socket, file transfer and exec streams. Core resolves instance ownership and application IDs from the database, and the API handles authentication and WebSocket framing. Guest output, health and exit statuses are informational. They have no authority over host resource enforcement or access to another instance. Incus WebSocket secrets and the vNode bearer token stay on the host.

## Integration test

Run `cargo build --workspace` and `python3 tests/incus_consoles.py` on a host with a running Incus daemon. The test creates a disposable directory pool and two Debian containers with their network devices disabled, and removes them afterward. `VNODE_TEST_IMAGE` selects a different compatible systemd container image. It covers authorization, terminal resizing, multiple viewers and reconnect history, stdin, process control, instance isolation, vNode restart, agent repair, update, and removal.

References: [Incus REST API](https://linuxcontainers.org/incus/docs/main/rest-api-spec/), [Incus interactive exec fields](https://github.com/lxc/incus/blob/v6.0.4/shared/api/instance_exec.go), and [systemd service shutdown behavior](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#TimeoutStopSec=).
