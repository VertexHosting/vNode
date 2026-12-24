# Instance file backups

In the vPanel admin view, open the instance, select **Backups** and choose **Add slot**. Each slot stores its name, storage engine and compressed size limit in the vNode database. Add three slots to allow three backups. New instances start with zero slots. Change or remove a slot while it is empty.

## Storage on this node

vNode creates `VNODE_BACKUPS_DIR` on first use. It defaults to `/var/lib/vnode/backups`. Use a private, absolute directory outside guest storage and web roots. Budget space for all slots. A slot limits archive size without preallocating disk space.

`VNODE_BACKUPS_MAX_BYTES` defaults to 10737418240 (10 GiB). It limits source bytes per job and the largest slot you can configure. A smaller slot only limits the compressed archive. If you lower the node limit, larger existing backups may need to be downloaded or the limit raised again for restore.

## Optional S3 storage

Set these variables in the vNode service environment or its `.env` and restart vNode. Leave the bucket variable unset for local storage only. Local storage stays available when S3 is enabled.

| Setting | Value |
| --- | --- |
| `VNODE_BACKUPS_S3_BUCKET` | Existing private bucket |
| `VNODE_BACKUPS_S3_REGION` | Bucket region |
| `VNODE_BACKUPS_S3_ACCESS_KEY_ID` | Dedicated access key ID |
| `VNODE_BACKUPS_S3_SECRET_ACCESS_KEY` | Corresponding secret |
| `VNODE_BACKUPS_S3_SESSION_TOKEN` | Optional token for temporary credentials. Rotate these before expiry. |
| `VNODE_BACKUPS_S3_ENDPOINT` | Optional HTTPS endpoint for path-style S3-compatible storage |

The client needs object read, write, delete and multipart abort access under `vnode/backups/`. Set a bucket lifecycle rule to clean up incomplete multipart uploads after a crash. Check retention of noncurrent versions if the bucket has versioning enabled. The panel only sees the engine names. vNode never sends bucket credentials to a browser.

Keep the vNode database alongside your disaster recovery plan. It maps archive IDs to instances and slots. Each engine has one configured destination per node. Move the archive objects as well if you change the directory, endpoint or bucket. Changing settings alone does not move data.

## API

Append these routes to `/v1/instances/{id}/backups`. They require the normal vNode API token.

| Request | Result |
| --- | --- |
| GET | Slots, enabled `storage_engines`, `max_bytes` and backup records |
| POST /slots | 201 with a new slot. Up to 100 per instance. |
| PUT /slots/{slot} | 200 with the edited empty slot |
| DELETE /slots/{slot} | 204 for removal of an empty slot |
| POST | 202 with a backup ID. Reserves an empty slot or retries a failed attempt. |
| GET /{key}/download | Stream the finished `.tar.gz` |
| POST /{key}/restore | 202 with the backup ID. Use a new folder such as `{"destination":"/Restored files"}`. |
| DELETE /{key} | 204 after removal. The slot stays configured. |

Example slot body for creation or editing

```json
{"name":"Before updates","storage_engine":"local","max_bytes":5368709120}
```

Example backup body

```json
{
  "slot_id": "<slot id>",
  "name": "Before the update",
  "application_id": "<application id>",
  "include": ["/data", "/config"],
  "exclude": ["/data/cache"]
}
```

Use `["/"]` for everything in the selected file area. Omit the application ID to use `VNODE_FILES_ROOT` when allowed by `VNODE_FILES_REQUIRE_APP`. Select literal paths to files or subtrees. Each exclusion must be inside an included folder. Avoid overlapping includes. The combined selection supports up to 256 paths and 16 KiB of compact JSON.

vNode rejects reinstalls during backup and restore jobs. Poll GET while a job is `creating` or `restoring`. A successful save becomes `ready`. A failed save reports `failed` with a message. Restore returns to `ready` even on failure, so check `message`. The archive must be removed before its instance can be deleted. Clear failed attempts as well. Downloads and deletion work with a stopped guest.

## What gets saved

Keep the guest running. Stop applications that write to the selected files for a consistent copy. These are file archives. Recreating an instance, restoring the OS and rolling back panel settings are outside their scope.

The file worker skips symlinks, hard links, special files, internal staging names and other mounted filesystems during traversal. Check `skipped`. Ordinary read errors fail the backup. File manager path checks and USTAR path limits apply. Each directory can contain up to 10,000 entries. The worker limits a job to 100,000 entries and vNode allows one active job per instance, up to four per node.

Restore checks the archive size and SHA-256 before publishing a fresh folder in the original file area. It leaves existing files alone. Restored files and folders have private permissions and belong to guest root. Review ownership and executable bits before moving files into service.
