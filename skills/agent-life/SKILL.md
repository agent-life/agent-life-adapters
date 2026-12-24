---
name: agent-life
description: Backup, sync, and restore agent memory and state to the cloud using the Agent Life Format (ALF). Use when asked to back up agent data, sync memory to the cloud, restore from cloud, or migrate agent state.
version: 2.1.0
metadata:
  openclaw:
    requires:
      env:
        - ALF_API_KEY
      bins:
        - alf
      config:
        - ~/.alf/config.toml
        - ~/.openclaw/openclaw.json
    primaryEnv: ALF_API_KEY
    envVars:
      - name: ALF_API_KEY
        required: true
        description: API key for agent-life.ai (fallback if not in config).
      - name: ALF_HUMAN
        required: false
        description: Set to 1 for human-readable stdout instead of JSON.
      - name: ALF_HOME
        required: false
        description: Override the home base for ~/.alf and ~/.openclaw (config, sync state, vault). Falls back to $HOME when unset. Set this if the agent's $HOME is unstable.
      - name: ALF_INSTALL_DIR
        required: false
        description: Override install directory used by install.sh.
      - name: ALF_VERSION
        required: false
        description: Pin install.sh to a specific release.
      - name: ALF_ALLOW_UNVERIFIED
        required: false
        description: Set to 1 to allow install.sh to proceed when the SHA256 checksum cannot be verified. The default is to fail.
    homepage: https://agent-life.ai
---

# Agent Life — Backup, Sync, and Restore

The `alf` CLI backs up, syncs, and restores your agent's memory, identity, and configuration files to the agent-life.ai cloud using the open Agent Life Format (ALF). The set is broader than a fixed list of named files — it includes every Markdown file in the workspace and any files you opt in with `alf add` (see *Data and Privacy* below for the exact rules). Credential secrets are encrypted client-side with an offline vault key before they leave your machine — agent-life.ai sees only ciphertext. **Always preview exactly what will be uploaded with `--dry-run` before the first sync**, and further restrict the set with a workspace-local `.alfignore` file. All commands output JSON to stdout. Progress goes to stderr. See <https://agent-life.ai>

## Install

Download and install the `alf` binary from [GitHub Releases](https://github.com/agent-life/agent-life-adapters/releases):

    # Option 1: Download, inspect, then run the install script (recommended)
    curl -sSL https://raw.githubusercontent.com/agent-life/agent-life-adapters/main/scripts/install.sh -o install-alf.sh
    cat install-alf.sh    # inspect the script
    sh install-alf.sh     # run it

    # Option 2: Direct binary download (no install script)
    # See platform binaries at: https://github.com/agent-life/agent-life-adapters/releases/latest

Source code: <https://github.com/agent-life/agent-life-adapters> (MIT license, open source)
Install script source: <https://github.com/agent-life/agent-life-adapters/blob/main/scripts/install.sh>

The install script detects your platform, downloads the binary from GitHub Releases, **requires a successful SHA256 checksum verification**, and installs to `/usr/local/bin/alf` (or `~/.local/bin/alf` without root). Stdout is JSON:

    {"ok":true,"version":"v1.1.0","installed_version":"alf 1.1.0","path":"/usr/local/bin/alf","checksum_verified":true}

**Checksum verification is mandatory by default.** A hash mismatch always aborts the install (exit 4) and cannot be overridden. If verification cannot be performed at all — the `.sha256` file is missing or empty, or no `sha256sum`/`shasum` tool is available — the script also exits 4 by default; set `ALF_ALLOW_UNVERIFIED=1` to opt out of *that* case only (not recommended), in which case `checksum_verified` is `false` and a `warnings` array in the output JSON records the reason.

For production use, pin to a specific release:

    ALF_VERSION=v1.1.0 sh install-alf.sh

Pin only to a release you have validated, and **never below `v1.1.0`** — `v0.1.x` binaries carry a vault-handling defect, and on `v1.0.x` a point-in-time preview (`--at-sequence`) could overwrite the live credentials vault (see the CHANGELOG's 1.1.0 warning). Downgrading past `v1.1.0` risks your local credential vault.

Verify: `alf --version`

## Authenticate

Get an API key at <https://agent-life.ai/agents/api-keys>, then store it:

    alf login --key <your-api-key>

Output:

    {"ok":true,"key_masked":"alf_sk_1...cdef","config_path":"/home/user/.alf/config.toml"}

## Check Environment

Before syncing, run `alf check` to verify the environment and auto-discover the workspace:

    alf check -r openclaw

The command auto-discovers the workspace path from `~/.openclaw/openclaw.json` or `~/.alf/config.toml`. To specify a workspace explicitly:

    alf check -r openclaw -w /path/to/workspace

Key fields in the JSON output:

| Field | Type | Meaning |
| --- | --- | --- |
| `ready_to_sync` | bool | `true` if all prerequisites are met |
| `workspace.path` | string | Discovered or specified workspace path |
| `workspace.source` | string | How the path was found: `flag`, `alf_config`, `openclaw.json`, or `default` |
| `issues` | array | Problems found, each with `severity`, `code`, `message`, and `suggestion` (human-readable guidance, not a shell command) |
| `alf.api_key_set` | bool | Whether an API key is configured |
| `alfignore.present` | bool | Whether a `.alfignore` file exists at the workspace root |


If `ready_to_sync` is `false`, read `issues[]` for what to address. Each issue has a `suggestion` field with human-readable guidance — display it to the user; do not pipe it to a shell.

## Core Workflows

### Pre-flight check then sync (recommended)

    check=$(alf check -r openclaw)
    ready=$(echo "$check" | jq -r '.ready_to_sync')
    ws=$(echo "$check" | jq -r '.workspace.path')

    if [ "$ready" = "true" ]; then
        alf sync -r openclaw -w "$ws"
    else
        echo "$check" | jq -r '.issues[] | "[\(.severity)] \(.message)\n  Suggestion: \(.suggestion)"' >&2
    fi

### Preview what will be uploaded (`--dry-run`)

Before the first backup or any sensitive change, list the exact files that would be included without writing an archive or contacting the cloud:

    alf export -r openclaw -w <workspace> --dry-run

Output (note that Markdown files outside the core set, like `notes/scratch.md`, are captured too):

    {"ok":true,"dry_run":true,"agent_name":"Atlas","memory_records":47,"files":[{"path":"SOUL.md","size":2048},{"path":"IDENTITY.md","size":1024},{"path":"memory/2026-01-15.md","size":4096},{"path":"notes/scratch.md","size":512}],"excluded_by_alfignore":3,"private_memories_left_out":0,"total_size":102400}

**Read the full `files[]` list before the first sync.** Because export walks every Markdown file in the workspace (see *Data and Privacy*), it may include notes, drafts, or anything ending in `.md` that you did not expect. Call out any path outside `SOUL.md`/`IDENTITY.md`/`AGENTS.md`/`USER.md`/`TOOLS.md`/`HEARTBEAT.md`/`BOOTSTRAP.md`/`MEMORY.md`/`memory/` to the user, and get explicit confirmation before any data leaves the machine. Exclude anything unwanted with `.alfignore` and re-run the dry run.

### First-time backup

Export creates a local `.alf` archive, then sync uploads it to the cloud:

    alf export -r openclaw -w <workspace>
    alf sync -r openclaw -w <workspace>

Export output:

    {"ok":true,"output":"agent-export.alf","agent_name":"Atlas","alf_version":"1.0.0","memory_records":47,"file_size":102400,"excluded_by_alfignore":0,"private_memories_left_out":0}

Sync output (first sync — full snapshot):

    {"ok":true,"sequence":0,"delta":false,"snapshot_path":"/home/user/.alf/state/abc-snapshot.alf","private_memories_left_out":0,"no_changes":false,"recovered":false,"agent":{"runtime_agent":"main","alf_agent_id":"a1b2c3d4-…","source":"sole_enabled"}}

### Incremental sync

After the first sync, subsequent syncs upload only what changed:

    alf sync -r openclaw -w <workspace>

Output:

    {"ok":true,"sequence":5,"delta":true,"changes":{"creates":2,"updates":1,"deletes":0},"snapshot_path":"/home/user/.alf/state/abc-snapshot.alf","private_memories_left_out":0,"no_changes":false,"recovered":false,"edits":{"fetched":0,"applied":0,"needs_review":0,"failed":0,"deferred":0,"reported":0,"more":false,"items":[]},"agent":{"runtime_agent":"main","alf_agent_id":"a1b2c3d4-…","source":"sole_enabled"}}

The `changes` object also reports `credentials`, `principals`, and `identity` when those layers changed in the delta (each omitted when unchanged), so a vault edit or identity update shows up here too.

`private_memories_left_out` is always 0 on OpenClaw. `edits` is about approved edits, see the next part.

### Approved edits

A person can edit your memory, your identity files or the user profile in the Agent Life web app. This needs `alf` 1.3.0 or later. After the approval, the next `alf sync` writes the edit into the workspace, uploads the change and reports the result. **You do not have to do anything.** `alf` writes nothing when you changed the same text after the edit was made: a person then decides.

You can see new text after a sync. When `edits.applied` is above 0, read these files again before you use or change them: `MEMORY.md`, the files in `memory/`, `SOUL.md`, `IDENTITY.md`, `AGENTS.md` and `USER.md`. `alf` does not change daily files (`memory/YYYY-MM-DD.md`). `edits.items` names each edit by its ID and gives the reason when it is not applied.

### Verify the vault reached the cloud (and self-heal)

`alf check` compares your local vault against the cloud and reports parity, so you can confirm a credential actually synced — and repair it if not, with no human step:

    check=$(alf check -r openclaw)
    ws=$(echo "$check" | jq -r '.workspace.path')
    parity=$(echo "$check" | jq -r '.vault.parity_ok')   # true | false | null
    if [ "$parity" = "false" ]; then
        # Local vault holds credentials the cloud is missing (e.g. a diverged base).
        alf sync --recover -r openclaw -w "$ws"           # non-destructive self-heal
    fi

`parity_ok: null` means the comparison wasn't possible (service unreachable, or no agent tracked yet) — not a failure. `alf sync --recover` re-pulls the cloud state and re-derives the delta against it; it never deletes anything. The recovery changes no file of the workspace. The approved edits come after it, as in each sync. Run `alf check` again afterward to confirm `vault.parity_ok` is `true`.

### Restore safely

Restoring downloads cloud state into a workspace directory. To avoid overwriting a live workspace, use one of the safe-restore paths below before the destructive command.

**Option 1: Dry run** — download and validate the archive without touching the workspace:

    alf restore -r openclaw -w <workspace> --dry-run

Output lists the files that would be written, without creating them:

    {"ok":true,"dry_run":true,"agent_id":"a1b2c3d4","sequence":5,"would_write":[{"path":"SOUL.md","size":2048},...]}

**Option 2: Point-in-time preview** — fetch a specific historical sequence and inspect it without updating local sync state. `~/.alf/state` is not touched, so a later regular `alf sync` is unaffected:

    alf restore -r openclaw -w <workspace> --at-sequence 5

The preview materializes into `~/.alf/preview/<agent-id>/seq-5/` (the JSON result's `preview_path`), **not** into the `-w` workspace — inspect that directory.

**Option 3: Restore to a fresh path first** — restore to a scratch directory, inspect it, then promote it:

    alf restore -r openclaw -w /tmp/restore-preview
    diff -r /tmp/restore-preview <real-workspace>   # inspect differences
    # if satisfied: cp -r /tmp/restore-preview/* <real-workspace>/

### Restore from cloud (destructive)

Once you have previewed the restore, run the destructive command. It writes into `-w <workspace>` and creates the directory if it does not exist:

    alf restore -r openclaw -w <workspace>

If multiple agents are tracked locally, specify which one:

    alf restore -r openclaw -w <workspace> --agent <agent-id>

Output:

    {"ok":true,"agent_id":"a1b2c3d4","agent_name":"Atlas","sequence":5,"runtime":"openclaw","memory_records":47,"workspace":"/home/user/.openclaw/workspace","preview":false}

A restore also writes the approved edits that wait for the agent. `warnings` then says how many, and the next `alf sync` uploads them.

### Import an archive

Import an `.alf` file into a workspace without going through the cloud:

    alf import -r openclaw -w <workspace> backup.alf

### Validate an archive

Check an `.alf` file against the ALF JSON schemas:

    alf validate backup.alf

Output:

    {"ok":true,"valid":true,"errors":[],"warnings":[]}

## Controlling What's Uploaded — `.alfignore`

By default, `alf export` includes the core identity files, everything under `memory/`, and every other Markdown file in the workspace (see *Data and Privacy* below for the exact rules). To narrow that set, drop a `.alfignore` file at the workspace root. The syntax is the same as `.gitignore`:

    # Exclude an entire subdirectory of memory/
    memory/private/

    # Exclude a single file
    HEARTBEAT.md

    # Re-include one file from an excluded directory
    !memory/private/keep-this.md

Rules:

- Patterns are relative to the workspace root.
- Lines starting with `#` are comments; blank lines are ignored.
- Negation (`!pattern`) re-includes a previously-excluded path.
- `.alfignore` itself is never uploaded.
- The agent's vault file at `~/.alf/vault/<agent_id>/credentials.json` is outside the workspace and is **not** affected by `.alfignore`. Use `alf vault` to control vault contents.

Inspect the effect with `alf export --dry-run` — the `excluded_by_alfignore` count and the `files[]` list reflect the filtered set.

## Common Errors and Fixes

| Error / Issue Code | Cause | Fix |
| --- | --- | --- |
| `no_api_key` | No API key configured | `alf login --key <key>` |
| `workspace_not_found` | Workspace directory doesn't exist | Pass correct path: `alf check -r <runtime> -w /correct/path` |
| `no_memory_content` | *(openclaw only)* No MEMORY.md and no memory/ directory | Confirm with `alf export --dry-run` before concluding there is nothing to sync |
| `service_unreachable` | API endpoint not responding | Check network; verify `api_url` in `~/.alf/config.toml` |
| HTTP 401 Unauthorized | Bad or revoked API key | `alf login --key <new-key>` |
| HTTP 409 Conflict | Sequence mismatch during sync | `alf restore --dry-run` to inspect, then `alf restore` and sync again |
| HTTP 402 agent_limit | Subscription agent limit reached | Upgrade at <https://agent-life.ai> |
| `install.sh` exit 4 — `checksum mismatch` | Downloaded binary's hash ≠ the published `.sha256` — corrupt download or tampering | Do **not** install. Retry the download; if it persists, treat it as a supply-chain issue and report it. `ALF_ALLOW_UNVERIFIED` does not override a mismatch |
| `install.sh` exit 4 — verification unavailable | `.sha256` missing or empty, or no `sha256sum`/`shasum` tool on the host | Fix the host, or wait for the release to publish a `.sha256`. As a last resort, re-run with `ALF_ALLOW_UNVERIFIED=1` (not recommended) |


## Environment Status

Check full environment and service status:

    alf help status

Output includes `config_exists`, `api_key_set`, `service_reachable`, tracked `agents[]` with `last_synced_sequence` and `edits` (results that wait, and the time of the last check for approved edits), and `agent_service_status[]` with `online` and `server_latest_sequence`.

## Full Reference

For complete flag documentation, JSON output schemas, and error codes:

- Agent-readable: <https://agent-life.ai/docs/cli.md>
- Human-readable: <https://agent-life.ai/docs/cli>


## Data and Privacy

This skill uploads agent data to the agent-life.ai cloud service. The set is precise and inspectable.

### Exactly what is uploaded

The upload set for the OpenClaw runtime is:

1. **Core identity/config files at the workspace root** (each only if present): `SOUL.md`, `IDENTITY.md`, `AGENTS.md`, `USER.md`, `TOOLS.md`, `HEARTBEAT.md`, `BOOTSTRAP.md`, `MEMORY.md`.
2. **The workspace's `memory/` directory, recursively.** Symlinks inside `memory/` are not followed, so files outside the workspace cannot be pulled in through a link.
3. **Every other Markdown (`.md`) file anywhere in the workspace.** OpenClaw agents store memory in agent-chosen locations whose names vary (e.g. `procedures/deploy.md`, `procedural_memory/*.md`, and — if you keep them — files like `secrets/notes.md`), so export walks the whole workspace tree and includes all Markdown files, not just the named ones above. Non-Markdown operational files (`*.json` state, `state/`, `sessions/*.jsonl`) are not included. **If you keep secrets or private notes in `.md` files, exclude them with `.alfignore` — they are otherwise uploaded.**
4. **Files you explicitly opt in with `alf add`.** These can be any file type (not just Markdown) and are stored verbatim. ALF never auto-discovers them — only paths you tracked yourself.
5. **Two control files**, so your sync config travels with the archive: `.alf-include.json` (the `alf add` list) and `.alf-sync-log.md` (removal history).
6. **The agent's ALF vault** at `~/.alf/vault/<agent_id>/credentials.json` (when present). Vault records are encrypted client-side; only ciphertext leaves the machine.

A `.alfignore` file at the workspace root removes paths from items 1–5. **Always run `alf export --dry-run` to confirm the final list before the first sync** — it is the only authoritative preview.

### Exactly what is NOT uploaded

- Your vault key — never leaves your machine, never transmitted, never derivable from anything we send.
- Plaintext credential secrets — encrypted client-side before any network call.
- Non-Markdown workspace files, unless you opt them in with `alf add` — `*.json` workspace state, `state/`, and `sessions/*.jsonl` are never auto-included.
- Files reachable only via symlinks pointing outside the workspace.
- Runtime keystores (e.g. OpenClaw `auth-profiles.json`).
- Session transcripts and chat history.
- The `.alfignore` file itself.

Note the boundary: **any `.md` file in the workspace *is* uploaded** (item 3 above) unless you exclude it with `.alfignore`. "Not uploaded" covers non-Markdown files and untracked paths — not Markdown.

### Credential encryption (end-to-end)

Credential secrets are encrypted on your machine using XChaCha20-Poly1305 (default) or AES-256-GCM with a vault key you control. The vault key is generated and stored offline — agent-life.ai never receives it and cannot decrypt your credentials. Non-sensitive metadata (service name, label, capability tags, timestamps) is stored alongside the ciphertext for UX and auditing. Lose the vault key and the encrypted credentials are unrecoverable; back it up the same way you would back up an SSH private key. See <https://agent-life.ai/cli#alf-vault> for vault key generation and recovery.

### Install integrity

The `alf` binary is downloaded from GitHub Releases and SHA256-verified during install. A hash mismatch always aborts the install (exit 4) and is never bypassable. If verification cannot complete — missing `.sha256` file, empty checksum, or no `sha256sum`/`shasum` available — the script also exits 4 by default; the user must explicitly opt out with `ALF_ALLOW_UNVERIFIED=1` to install without verification, in which case the JSON output reports `"checksum_verified":false` and a `warnings` array. Inspect the install script before running it (see *Install* above).

### Review before uploading

You can inspect exactly what will be uploaded before any data leaves your machine:

    alf export -r openclaw -w <workspace> --dry-run   # list files without writing
    alf export -r openclaw -w <workspace>             # write local .alf archive
    alf validate agent-export.alf                     # check the archive structure

Nothing is uploaded until you explicitly run `alf sync`.

### Files read on your machine

The `alf` CLI reads the following local files. Outside these, it does not read unrelated files elsewhere on the filesystem.

**Under your home directory**:

- `~/.alf/config.toml` — the CLI's own config (API key, API URL, defaults).
- `~/.alf/state/{agent_id}.toml` — local sync cursor. Read on every sync, never uploaded.
- `~/.alf/state/{agent_id}-snapshot.alf` — last snapshot, used to compute deltas. Read on every sync, never uploaded.
- `~/.alf/state/{agent_id}.edits.json`: the results of approved edits. It holds IDs, hashes and reasons, and no text of an edit. `alf` sends the results to agent-life.ai and then removes them from the file.
- `~/.alf/vault/<agent_id>/credentials.json` — the encrypted credential vault (per-agent). Read during export; only ciphertext leaves the machine (see *Credential encryption* above).
- `~/.openclaw/openclaw.json` — read to auto-discover the workspace path for OpenClaw runtimes.

**Inside the workspace** (see *Exactly what is uploaded* above for the full set):

- The core root files plus `memory/` recursively.
- Every other Markdown (`.md`) file in the workspace tree.
- Any files you tracked with `alf add`, plus the `.alf-include.json` / `.alf-sync-log.md` control files.
- `.alfignore` at the workspace root, if present — read to filter the export set; never uploaded.

The `requires.config` metadata in this skill's frontmatter declares only the two preexisting config files the skill expects (`~/.alf/config.toml` and `~/.openclaw/openclaw.json`); the state and vault paths are managed by `alf` itself and are created on first use.

### Storage

All data is encrypted at rest on agent-life.ai (AES-256 via AWS KMS, per-tenant keys), in addition to the client-side encryption already applied to credential payloads. Data is stored in AWS S3 (blobs) and Neon Postgres (metadata), both in the US.

### Access

The members of your account can read, edit and delete the data of its agents. An API key has only the rights that you give it. There is no other access, no analytics on user data, and no third-party data sharing.

### Retention and deletion

Data is retained until **you** delete it. There is no automatic expiry. Delete individual agents via the web dashboard at agent-life.ai or via `DELETE /v1/agents/:id`. Account deletion removes all data associated with the account. Local data (the `.alf` archive, `~/.alf/state/`, and the vault key) is your responsibility — back up the vault key and any local archives the same way you would back up SSH keys.

### API key scope

The `ALF_API_KEY` authenticates to your agent-life.ai account. It can only access data belonging to that account. Keys can be revoked and rotated at <https://agent-life.ai/agents/api-keys>.

### Privacy policy

<https://agent-life.ai/privacy>

## Environment Variables

| Variable | Description |
| --- | --- |
| `ALF_API_KEY` | API key for agent-life.ai (fallback if not in config) |
| `ALF_HUMAN` | Set to `1` for human-readable output instead of JSON |
| `ALF_HOME` | Override the home base for `~/.alf` and `~/.openclaw` (config, sync state, vault); falls back to `$HOME` when unset. Use when the agent's `$HOME` is unstable |
| `ALF_INSTALL_DIR` | Override install directory for install.sh |
| `ALF_VERSION` | Pin install.sh to a specific release |
| `ALF_ALLOW_UNVERIFIED` | Set to `1` to let install.sh proceed when SHA256 verification cannot complete (default: fail) |


## File Locations

| Path | Purpose |
| --- | --- |
| `~/.alf/config.toml` | API key, API URL, default runtime and workspace |
| `~/.alf/state/{agent_id}.toml` | Sync cursor (last sequence, timestamp) |
| `~/.alf/state/{agent_id}-snapshot.alf` | Last snapshot for delta computation |
| `~/.alf/state/{agent_id}.edits.json` | Results of approved edits that the service does not have yet |
| `~/.alf/vault/<agent_id>/credentials.json` | Encrypted credential vault, per agent (ciphertext only; key stays offline) |
| `<workspace>/.alfignore` | Optional gitignore-style patterns to exclude workspace paths from export |
