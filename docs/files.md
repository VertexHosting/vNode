# Instance files

Base URL for all examples is `/v1/instances/{id}/files`, where `id` is the vNode instance ID. Use a running Linux container or VM. Send `Authorization: Bearer <API_TOKEN>` from the panel backend over TLS or a private encrypted connection. Keep the token out of browsers and URLs. It grants node administration rights.

## Requests

Paths are absolute **within the selected guest directory**. URL-encode query values. Use UTF-8 JSON with `Content-Type: application/json` except for raw uploads. Every request accepts an optional `application_id` in the same place as `path`. It selects the application's configured working directory for both source and destination.

| Method and suffix | Input | Success |
| --- | --- | --- |
| `GET` at base | Query `path=/` | `data.entries` sorted by name |
| `POST` at base | JSON action from the table below | `data.state` or streaming progress |
| `PUT /upload` | Query `path`, optional `overwrite` and `mode`. Raw bytes, including chunked transfer | `data.bytes` |
| `GET /download` | Query `path` | Binary attachment with Content-Length |
| `GET /text` | Query `path` | `data.text` as UTF-8 |
| `PUT /text` | Query `path`, optional `overwrite` and `mode`. JSON body `{"text":"hello\n"}` | `data.bytes` |

For example, set `FILES="$VNODE_URL/v1/instances/$ID/files"` and run the following against a disposable guest.

```sh
curl -fsS -H "Authorization: Bearer $API_TOKEN" -H 'Content-Type: application/json' \
  -d '{"action":"mkdir","path":"/demo","mode":"0750"}' "$FILES"

curl -fsS -H "Authorization: Bearer $API_TOKEN" --upload-file ./config.txt \
  "$FILES/upload?path=/demo/config.txt"

curl -fsS -H "Authorization: Bearer $API_TOKEN" \
  "$FILES/download?path=/demo/config.txt" -o ./download.txt

curl -fsS -X PUT -H "Authorization: Bearer $API_TOKEN" -H 'Content-Type: application/json' \
  -d '{"text":"enabled=true\n"}' "$FILES/text?path=/demo/config.txt&overwrite=true"

curl -fsSN -H "Authorization: Bearer $API_TOKEN" -H 'Content-Type: application/json' \
  -d '{"action":"compress","path":"/demo","destination":"/demo.tar.gz"}' "$FILES"
```

A listing response looks like this. Size is the inode size in bytes, not recursive directory usage. UID and GID are guest IDs. Modification time is Unix seconds. Types are `file`, `directory`, `symlink` and `special`. No symlink targets are read.

```json
{"status":200,"code":"(๑>◡<๑)","data":{"entries":[
  {"name":"config.txt","type":"file","size_bytes":13,"uid":0,"gid":0,"mode":"0644","modified_at":1797033600}
]}}
```

### POST actions

All bodies require `action` and `path`. Use a full destination including the new name. The parent must already exist. Flags are booleans and default to false. Modes are octal strings from `"0000"` to `"0777"` with an optional leading zero.

| Action | Additional fields | Effect |
| --- | --- | --- |
| `create` | optional `mode`, `overwrite` | Create an empty regular file. Overwrite truncates by replacement |
| `mkdir` | optional `mode` | Create one directory |
| `move` | `destination`, optional `overwrite` | Rename or move within the same filesystem |
| `copy` | `destination`, optional `overwrite` | Copy one file or recursively copy a directory |
| `delete` | optional `recursive` | Unlink one entry, or delete an entire tree when recursive. A symlink itself can be deleted |
| `chmod` | `mode` | Change regular file or directory permissions without recursion |
| `compress` | `destination`, optional `overwrite` | Create a gzip-compressed USTAR archive including the source basename |
| `extract` | `destination` | Expand a tar.gz into a new directory |

Examples of bodies for scoped and recursive operations:

```json
{"action":"move","application_id":"0123456789abcdef0123456789abcdef","path":"/old.txt","destination":"/new.txt"}
```

```json
{"action":"delete","path":"/demo","recursive":true}
```

Successful short mutations return HTTP 200 with `data.state="complete"`. Existing files require explicit `overwrite=true` or JSON `"overwrite":true`. Directories are never merged or replaced. New uploads and empty files default to 0644 and directories to 0755. Edits and uploads replacing a regular file keep its owner, group and ordinary mode bits unless a mode is supplied. Replacing the inode can discard extended attributes and ACLs. Copies preserve ordinary mode bits. New content is created as guest root. Extracted files and directories use private 0600 and 0700 modes subject to the guest umask.

### Streaming progress and errors

Copy, compression, extraction and recursive deletion return HTTP 200 with `application/x-ndjson` once progress starts. Parse complete newline-delimited JSON objects across HTTP chunks. Progress reports cumulative entries visited and file bytes processed, excluding archive headers and compression. Deletion counts removed entries with zero bytes. Small jobs may report only one progress update. Disable reverse proxy response buffering for live updates.

```json
{"status":202,"code":"(￣▽￣)ゞ","data":{"state":"running","progress":{"entries":4,"bytes":1048576}}}
{"status":200,"code":"(๑>◡<๑)","data":{"state":"complete"}}
```

Only the final complete frame confirms success. After headers have been sent a failure appears as a final error frame with a numeric status and `data.message`. Treat a disconnected stream without confirmation as indeterminate. Recheck the destination before retrying. For binary transfers track bytes on the client and verify the download length.

| Status | Meaning |
| --- | --- |
| 400 | Invalid input, unsafe syntax, wrong type, malformed archive or interrupted upload |
| 401 | Missing or invalid node token |
| 403 | Policy, permissions, hard link, symlink or mount boundary |
| 404 | Unknown instance, application or path |
| 409 | Existing destination, nonempty directory or instance unavailable for file operations |
| 413 | Body, file, entry count, nesting or expanded data limit exceeded |
| 429 | All 16 node-wide operation slots are busy |
| 502 | Incus or guest operation failed |
| 504 | Operation deadline passed |
| 507 | Guest storage or quota exhausted |

## Configuration and security boundaries

Set these optional environment variables before starting vNode.

| Variable | Default | Meaning |
| --- | --- | --- |
| `VNODE_FILES_ROOT` | `/` | Existing absolute guest directory for file operations. Set to a dedicated directory such as `/srv/apps` for restricted deployments |
| `VNODE_FILES_REQUIRE_APP` | `false` | Require an application ID on every file request. Its working directory must also be under the configured root |
| `VNODE_FILES_UPLOAD_BYTES` | `1073741824` | Maximum bytes per upload, including chunked transfers and text writes |
| `VNODE_FILES_OPERATION_BYTES` | `2147483648` | Maximum cumulative file bytes for a copy, compression or extraction |
| `VNODE_FILES_TIMEOUT_SECONDS` | `300` | Deadline for a guest operation including transfer. Incus connection timeouts can fail sooner |

Numeric settings are positive integers. Text is limited to 1 MiB decoded, and JSON requests also have Axum's 2 MiB limit. Directory listings are capped at 10,000 entries and 8 MiB of serialized metadata. Paths are limited to 64 components, 255 bytes per component and 4096 bytes overall. Use canonical paths without trailing or duplicate separators, dot components, backslashes, controls or reserved `.vnode-files-` names. Only listing accepts the scoped root itself. Names must be UTF-8.

- The bearer token is a trusted panel credential. With the default root it can access sensitive **guest** data. Restrict the root and enforce which instance and application a customer may access in the panel. File settings do not restrict separate administrator routes such as exec or terminal.
- vNode uses the [Incus file API](https://raw.githubusercontent.com/lxc/incus/v6.0.4/cmd/incusd/instance_file.go) to place an embedded static executable at a random guest-root path with mode 0700. It unlinks itself on startup and performs one operation through Incus exec streams. User paths are never used as host paths or shell commands. No public SFTP server, SSH or vnode-agent is required. VMs need the standard Incus agent. The guest must run the same Linux executable architecture as vNode, allow execution on a writable root and support openat2 and renameat2.
- Linux resolves paths relative to directory descriptors with BENEATH, NO_SYMLINKS and NO_XDEV. This also excludes separate guest mounts such as procfs, bind mounts and mounted data volumes. Regular files with multiple hard links are rejected for reads and edits. The guest kernel and Incus isolation are trusted. A compromised guest or guest administrator can falsify results or modify the guest filesystem concurrently. Avoid host bind mounts and privileged guest configurations.
- Uploads use bounded frames and require an explicit end marker. Writes, copies and archives use exclusive staging names and atomic rename. Failure before commit leaves an existing destination intact. Cleanup is best effort. A worker killed abruptly can leave a hidden staging file or directory, or an executable if startup failed. Recursive deletion is incremental and can be partial.
- Archives support regular files and directories only. Extraction rejects traversal, duplicate paths, links, devices, sparse formats, PAX and GNU extension records. No ownership, permissions or executable bits are restored from archive metadata. Both compressed input and actual inflation are bounded by the operation budget plus 16 MiB for headers and padding. File bytes have the stricter operation budget. At most 10,000 archive or copy entries and 10,000 created extraction directories are allowed. No recursive unpacking occurs. ZIP is unsupported.

## Verification

Build with `cargo build -p vnode -p vnode-agent`. The build script compiles the worker with its own locked Cargo manifest and bundles it into vNode. The separate vnode-agent binary is used only for the test that registers a managed application. Run `cargo test --manifest-path crates/vnode-core/file-worker/Cargo.toml` and `python3 -B tests/incus_files.py`. The live test uses disposable Debian 13 guests on Incus with KVM and a temporary pool. It tests ordinary file management before registering an application.
