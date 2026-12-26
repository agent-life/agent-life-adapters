# alf CLI Reference

> Machine-readable reference for the `alf` command-line tool.
> Agent-optimized: every command documents its JSON output schema,
> error codes, and common workflows.
>
> Version: 1.3.3 | Updated: 2026-12-26
> HTML: <https://agent-life.ai/docs/cli>
> Markdown: <https://agent-life.ai/docs/cli.md>

## Global Flags

| Flag | Env Var | Default | Description |
|---|---|---|---|
| `--human` | `ALF_HUMAN=1` | off | Switch stdout from JSON to human-readable text |
| `--agent ALIAS_OR_ID` | `ALF_AGENT` | sole enabled agent | Select the agent to operate on (see [Agent selection](#agent-selection)) |

All commands output structured JSON to stdout by default (`alf help`'s prose topics — overview/files/troubleshoot — are the one exception; `alf help status` is JSON). Progress messages go to stderr.
Use `--human` (or set `ALF_HUMAN=1`) to switch stdout back to human-readable colored text.

### Agent selection

An install can host several agents. `alf check` discovers them and records one
`[[agents]]` row per agent in `~/.alf/config.toml` (each row carries a stable
`alf_agent_id`, the runtime alias, the workspace, and an `enabled` flag — the only
field users edit). Agent-scoped commands (`sync`, `export`, `import`, `add`,
`restore`, `purge`, the `vault` subcommands, and `mcp serve`) pick the current agent by precedence:

1. `--agent <alias-or-id>` (global flag; long-only)
2. non-empty `ALF_AGENT` environment variable
3. otherwise: the **sole enabled** mapped agent — with several enabled agents the
   command errors (`agent_selection_ambiguous`) and asks for an explicit selector.

A first `sync`/`export` on an empty mapping discovers and maps the install's agents
automatically (lazy init), so the single-agent flow needs no flags. For
`restore`/`purge`, a UUID that is not in the mapping is used verbatim
(restore-by-UUID onto a fresh host), and an empty mapping falls back to the single
tracked agent in `~/.alf/state/`.

## Environment variables

| Variable | Effect |
|---|---|
| `ALF_HOME` | Overrides the home base alf derives its paths from. When set, `~/.alf` (config, sync state, vault) and the runtime homes (`~/.openclaw` / `~/.zeroclaw` / `~/.hermes`) are resolved under `$ALF_HOME` instead of `$HOME` — e.g. `ALF_HOME=/data` puts the config at `/data/.alf/config.toml`. Use it when the agent's `$HOME` is unstable. Unset ⇒ falls back to `$HOME` (`%USERPROFILE%` on Windows), i.e. the original behavior. |
| `ALF_HUMAN` | `1` switches stdout from JSON to human-readable text (same as `--human`). |
| `ALF_AGENT` | Agent alias-or-id used when `--agent` is omitted (see [Agent selection](#agent-selection)). |
| `ALF_API_KEY` | API key, used when `service.api_key` is absent from `~/.alf/config.toml`. |
| `ALF_API_URL` | Service URL fallback. It applies only when `~/.alf/config.toml` holds the default URL `https://api.agent-life.ai`, that is, when the file sets no `service.api_url` or sets the default. Any other URL in the file wins. See [Self-hosted site](#self-hosted-site). |
| `ALF_CA_FILE` | PEM file with more root certificates, used when `~/.alf/config.toml` sets no `service.ca_file` (a `ca_file` in the config file wins). An empty value is ignored. See [Self-hosted site](#self-hosted-site). |
| `ALF_VAULT_KEY` | Default env var name for a base64 vault key (see [Vault key flags](#vault-key-flags)). |

## Runtime and workspace defaults

`--runtime` (`-r`) and `--workspace` (`-w`) are optional on every command. When a flag is
omitted it falls back to the `[defaults]` table in `~/.alf/config.toml`:

    [defaults]
    runtime = "openclaw"            # used when -r is omitted (built-in fallback: "openclaw")
    workspace = "/path/to/agent"    # used when -w is omitted

Precedence is **CLI flag › `[defaults]` › built-in**. `runtime` always resolves (to `openclaw`
when nothing is set); `workspace` has no built-in default, so a command that needs one fails with
an actionable error when neither the flag nor `[defaults] workspace` supplies it. (`alf check`
additionally falls back to `~/.openclaw/openclaw.json` then `~/.openclaw/workspace` — see below.)
Because of this, the per-command "Required" columns mark `-r`/`-w` as **No**: they are mandatory
on the command line only when no config default is set.

Supported runtimes are `openclaw`, `zeroclaw`, `hermes`, and `generic`. The `generic` runtime has
no auto-discovery — it is driven by a `.alf-map.json` at the workspace root (see
[The generic runtime map file](#the-generic-runtime-map-file-alf-mapjson)) and requires an explicit
workspace. For `hermes` the workspace *is* the
profile home (`HERMES_HOME`, default `~/.hermes`; named profiles under `~/.hermes/profiles/<name>/`),
and `alf check` defaults `-w` to `$HERMES_HOME` or `~/.hermes`. One profile is one agent — one `.alf`.

## Quick Reference

| Command | Purpose | Requires API Key |
|---|---|---|
| `alf check` | Pre-flight environment diagnostics | No (but checks if set) |
| `alf login` | Store API key | No |
| `alf export` | Workspace → .alf archive | No |
| `alf add` | Track an arbitrary workspace file so sync includes it | No |
| `alf sync` | Incremental sync to cloud (`--all` syncs every enabled agent) | Yes |
| `alf restore` | Download and restore from cloud | Yes |
| `alf agents` | List mapped agents; enable/disable them for sync | No |
| `alf purge` | Delete cloud sync data and agent registration | Yes |
| `alf import` | .alf archive → workspace | No |
| `alf validate` | Validate .alf archive | No |
| `alf vault` | Layer 4 vault: keygen, add/encrypt/decrypt/list/delete, rotate-key, migrate | No (add/encrypt/decrypt/rotate-key need a key) |
| `alf help` | Help topics and status | No |
| `alf mcp serve` | Run the stdio MCP server (13 tools + background watch loop) | Yes (for the sync/restore tools) |

### Vault key flags

Used by `alf import`, `alf restore`, and `alf vault add` / `encrypt` / `decrypt`.
**`alf export` and `alf sync` do not take a vault key** — the ALF vault is already
ciphertext, so export/sync copy it verbatim (see [`alf vault`](#alf-vault)).

- **`alf vault add` / `alf vault encrypt`:** require a key — they AEAD-encrypt a credential.
- **`alf vault decrypt`:** requires a key — it decrypts one record.
- **`alf import` / `alf restore`:** a key is needed only to decrypt **legacy** archives whose Layer 4 came from a runtime keystore. Records the agent added with `alf vault add` (tagged `alf-vault`) are restored as-is and need no key. When a needed key is absent, those legacy rows are reported in `warnings`; `<not-exported>` metadata-only rows are skipped.

| Flag | Description |
|---|---|
| `--vault-key-file PATH` | File with base64-encoded 32-byte key |
| `--vault-key-env VAR` | Env var name holding base64 key (default var: `ALF_VAULT_KEY`) |

Default key file if none of the above apply: `~/.<runtime>/state/<alf-agent-id>/.alf-vault-key` for the selected agent (openclaw/zeroclaw/hermes), falling back to the legacy install-scoped `~/.<runtime>/state/.alf-vault-key` only when no agent is mapped. The `generic` runtime has no default key path for plain CLI vault commands (pass `--vault-key-file` or `ALF_VAULT_KEY`); `alf mcp serve` auto-generates `~/.alf/vault-keys/<alf-agent-id>.key` when no key resolves.

---

## alf check

Pre-flight diagnostic. Discovers the workspace, verifies resources, reports readiness.
Run this first before any other command — it tells you whether sync will work and surfaces guidance when not.

### Usage

    alf check -r <runtime> [-w <workspace>]

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `--runtime` | `-r` | No | `openclaw`, `zeroclaw`, `hermes`, or `generic` |
| `--workspace` | `-w` | No | Workspace path (auto-discovered if omitted) |

### Workspace Auto-Discovery

When `-w` is omitted, the workspace is resolved per runtime. For **openclaw**:

1. `defaults.workspace` in `~/.alf/config.toml`
2. `agents.defaults.workspace` in `~/.openclaw/openclaw.json`
3. `~/.openclaw/workspace` (default)

For **zeroclaw**: `workspace_dir` in `~/.zeroclaw/config.toml`, then `~/.zeroclaw`.
For **hermes**: `$HERMES_HOME`, then `~/.hermes`. The **generic** runtime never
auto-discovers — without `-w` (or `[defaults] workspace`) it reports `"unresolved"`.

The `workspace.source` field in the output reports which method was used: `"flag"`, `"alf_config"`, `"openclaw.json"`, `"zeroclaw_config"`, `"hermes_env"`, `"default"`, or `"unresolved"`.

### JSON Output (success)

    {
      "ok": true,
      "version": "1.3.3",
      "runtime": "openclaw",
      "ready_to_sync": true,
      "workspace": {
        "path": "/home/user/.openclaw/workspace",
        "source": "openclaw.json",
        "exists": true,
        "writable": true
      },
      "resources": {
        "soul_md": true,
        "identity_md": false,
        "agents_md": true,
        "user_md": true,
        "memory_md": true,
        "memory_dir": true,
        "daily_logs": { "count": 10, "latest": "2026-03-12.md" },
        "active_context": true,
        "project_files": { "count": 2 },
        "agent_id": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d"
      },
      "openclaw": {
        "config_found": true,
        "workspace_configured": "/home/user/.openclaw/workspace"
      },
      "alf": {
        "config_exists": true,
        "api_key_set": true,
        "agent_tracked": true,
        "last_synced_sequence": 5,
        "last_synced_at": "2026-03-12T09:00:00Z",
        "service_reachable": true
      },
      "env": {
        "home": "/home/user",
        "alf_home": "/data/alf",
        "alf_api_key_set": true,
        "alf_vault_key_set": false
      },
      "vault": {
        "path": "/home/user/.alf/vault/a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d/credentials.json",
        "exists": true,
        "credential_count": 3,
        "server_credential_count": 3,
        "parity_ok": true
      },
      "issues": [],
      "suggestions": ["Run: alf sync -r openclaw -w /home/user/.openclaw/workspace"]
    }

Field notes:

- `version` — the `alf` CLI version (`CARGO_PKG_VERSION`), distinct from the archive's `alf_version` format version.
- `env` — `home`, `alf_home`, and `alf_human` are omitted when the corresponding variable is unset. The `*_set` booleans (`alf_api_key_set`, `alf_vault_key_set`) report **presence only**; secret values are never included in the output.
- Not shown above: an `alfignore` object (`{"present": bool}`) is always emitted, and for supported runtimes an `agents` section reports WP0 discovery (`first_run`, the discovered agent rows, `new`/`removed`/`drift` counts) — this is where the `[[agents]]` mapping recording described under [Agent selection](#agent-selection) surfaces.
- `vault` — `path` is the selected agent's vault (`~/.alf/vault/{alf_agent_id}/credentials.json`; mapping-less hosts still report the legacy install-scoped `~/.alf/vault/credentials.json`) and honors `ALF_HOME`; `credential_count` is omitted when the vault file is absent or unparseable (`exists` still reflects the file's presence). `server_credential_count` is the service's delta-folded count from `GET /v1/agents/:id`, and `parity_ok` is whether it matches the local count — both omitted when the service is unreachable or no agent is tracked. When `parity_ok` is `false`, a `vault_not_synced` warning is added to `issues[]` whose suggestion is `alf sync --recover` (the credential self-heal). Counts/ids only — no plaintext leaves the machine.
- `alf.last_synced_at` / `last_synced_sequence` — omitted when the agent has never synced.

### JSON Output (issues found)

    {
      "ok": false,
      "runtime": "openclaw",
      "ready_to_sync": false,
      "workspace": { "path": "/home/user/.openclaw/workspace", "source": "default", "exists": false, "writable": false },
      "resources": { ... },
      "alf": { "config_exists": false, "api_key_set": false, "agent_tracked": false, "last_synced_sequence": null, "service_reachable": false },
      "issues": [
        { "severity": "error", "code": "workspace_not_found", "message": "Workspace directory not found at ...", "suggestion": "Pass the correct workspace path: alf check -r openclaw -w /path/to/workspace" },
        { "severity": "error", "code": "no_api_key", "message": "No API key configured", "suggestion": "Run: alf login --key <your-api-key>" }
      ],
      "suggestions": ["Get an API key at https://agent-life.ai/agents/api-keys"]
    }

### Issue Codes

| Code | Severity | Meaning | Typical suggestion |
|---|---|---|---|
| `workspace_not_found` | error | Workspace directory doesn't exist | Pass correct `-w` path |
| `workspace_not_writable` | warning | Workspace exists but isn't writable | Check permissions |
| `workspace_empty` | warning | *(openclaw only)* No `.md` files in workspace root | Workspace may not be initialized |
| `no_soul_md` | warning | *(openclaw only)* `SOUL.md` not found | Agent has no persona file; display name still comes from `IDENTITY.md` `Name` when present, else the workspace folder name |
| `no_memory_content` | warning | *(openclaw only)* No `MEMORY.md` and no `memory/` directory | Nothing to sync yet |
| `memory_dir_empty` | warning | *(openclaw only)* `memory/` exists but has no `.md` files | No daily logs yet |
| `no_api_key` | error | No API key in `~/.alf/config.toml` | `alf login --key <key>` |
| `service_unreachable` | error | API endpoint not responding | Check network, API URL |
| `openclaw_config_not_found` | info | `~/.openclaw/openclaw.json` not found | OpenClaw may not be installed |
| `workspace_mismatch` | warning | `-w` path differs from `openclaw.json` configured path | May be intentional |
| `agent_discovered_new` | info | Discovery found a new agent (recorded disabled) | Enable with `alf agents enable` |
| `agent_removed` | warning | A mapped agent is no longer present in the install | Row is kept; disable or clean up manually |
| `agent_identity_drift` | warning | Workspace `.alf-agent-id` disagrees with the mapping | Investigate before syncing (sync fails closed) |
| `agent_id_not_persisted` | warning | The agent id could not be written to the workspace | Check workspace permissions |
| `agents_mapping_skipped_flag_workspace` | info | `-w` pointed outside the install; discovery skipped | Run without `-w` to record the mapping |
| `agent_discovery_failed` | warning | The adapter's agent discovery errored | See message; check install layout |
| `vault_migration_failed` | warning | Legacy→per-agent vault migration failed | See message; `alf vault migrate` |
| `vault_not_synced` | warning | Local vault count ≠ service count | `alf sync --recover` (credential self-heal) |

The four codes marked *(openclaw only)* assert an OpenClaw workspace layout — a root `SOUL.md` / `MEMORY.md` and a `memory/` directory of daily logs. Other runtimes keep their memories elsewhere (ZeroClaw in `data/memory/brain.db`, Hermes in `memories/`, generic wherever `.alf-map.json` points), so `alf check` does not emit these for `zeroclaw`, `hermes`, or `generic`. Use `alf export --dry-run` to see what any runtime would actually pack.

---

## alf login

Store an API key for the agent-life sync service.

### Usage

    alf login --key <api-key>

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `--key` | `-k` | No | API key to store. Without `--key`, attempts interactive login (not yet implemented). |

### JSON Output (success)

    {
      "ok": true,
      "key_masked": "alf_sk_1...cdef",
      "config_path": "/home/user/.alf/config.toml"
    }

### JSON Output (error — interactive login)

    {
      "ok": false,
      "error": "Interactive login not yet implemented. Use: alf login --key <your-api-key>",
      "hint": "Get an API key at https://agent-life.ai/agents/api-keys"
    }

---

## alf export

Export an agent's complete state from a framework workspace to an `.alf` archive.

**Credentials (Layer 4):** The archive's Layer 4 is the agent's ALF vault — `~/.alf/vault/<alf-agent-id>/credentials.json` (legacy mapping-less installs: `~/.alf/vault/credentials.json`), already AEAD-encrypted by [`alf vault add`](#alf-vault) — copied in verbatim. `export` reads no vault key and never decrypts or re-encrypts. ALF does not capture any runtime keystore.

### Usage

    alf export -r <runtime> -w <workspace> [-o <output>]

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `--runtime` | `-r` | No | `openclaw`, `zeroclaw`, `hermes`, or `generic` |
| `--workspace` | `-w` | No | Path to the agent workspace directory |
| `--output` | `-o` | No | Output file path (default: auto-generated in current directory) |
| `--dry-run` | | No | Preview the files that would be archived without writing anything |

### JSON Output (success)

    {
      "ok": true,
      "output": "/home/user/agent-export-2026-03-14.alf",
      "agent_name": "Atlas",
      "alf_version": "1.0.0",
      "memory_records": 47,
      "file_size": 102400,
      "excluded_by_alfignore": 0,
      "private_memories_left_out": 0,
      "warnings": ["2 key(s) in ~/.hermes/.env are not backed up in the ALF vault …"]
    }

`warnings` (omitted when empty) carries non-fatal adapter advisories. The Hermes adapter uses it to flag API keys in `~/.hermes/.env` that are not in the encrypted vault — vault them with [`alf vault add`](#alf-vault) so they travel with the agent. `alf sync` prints the same advisories. ALF never copies plaintext `.env` into the archive.

### ZeroClaw: private memories and agent files

**Private memories stay on the host.** ZeroClaw 0.9.1 can keep a memory for one person: a row of `brain.db` with a `principal_id`. `alf export` and `alf sync` leave these rows out. `private_memories_left_out` says how many. It is always present, and it is 0 for other runtimes. alf also leaves out the raw copy of a database that can hold such rows, and a warning names the file. The other memories of the database are in the backup as records. `alf restore` and `alf import` do not change the private rows of the host.

Snapshots and deltas that an alf before this version uploaded can hold private memories, with no owner. The next `alf sync` deletes them from the current state. The stored snapshots and deltas keep them, and the members of your account can read them in the history. A restore from such an old state onto a new host makes them shared memories.

#### Remove old private memories from the cloud

Do this only when the older syncs of an agent can hold private memories:

1. Install alf 1.3.0 or later on each host that syncs the agent. Restart each `alf mcp serve`. An older alf uploads the private memories again.
2. Run `alf purge -r zeroclaw --agent <alias-or-id>`.
3. Run `alf sync -r zeroclaw --agent <alias-or-id>`. It uploads a new snapshot without the private memories.

`alf purge` also deletes the older history of the agent and its approved edits that wait. You cannot get them back, also not with `--at-sequence`. **Do not do this for a hosted agent: the purge destroys its runtime.**

**The files of each agent are in its backup.** These are `SOUL.md`, `IDENTITY.md`, `AGENTS.md`, `USER.md`, `TOOLS.md`, `HEARTBEAT.md` and `MEMORY.md` in `agents/<alias>/workspace`, or in the folder of `[agents.<alias>.workspace] path`. The sections of `MEMORY.md` are memory records. A restore replaces these files of the agent, but not the same files in the install folder, which all agents share. alf reads no files when the folder is outside the ZeroClaw folder or belongs to another agent, and it gives a warning. `.alfignore` patterns are relative to the install folder.

---

## alf add

Track an arbitrary workspace file so `alf sync` includes it. Known files (SOUL.md, IDENTITY.md, `memory/`…) are always covered; `alf add` extends coverage to anything else — a report, a CSV. Beyond each adapter's documented collection set (note: the OpenClaw adapter automatically captures **every** workspace `.md` file; `.alfignore` applies), ALF does not walk the workspace for arbitrary files — the agent opts each one in.

The tracked set is recorded in **`<workspace>/.alf-include.json`** (itself synced, so it travels on restore). Tracked files are preserved byte-identically under `raw/{runtime}/` and written back on restore. Deleting a tracked file and running `alf sync` prunes it from the list and appends a note to **`.alf-sync-log.md`**.

### Usage

    alf add <path> -r <runtime> -w <workspace>

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `<path>` | | No | Path to the file to track (workspace-relative, or any path with `--external`) |
| `--runtime` | `-r` | No | `openclaw`, `zeroclaw`, `hermes`, or `generic` |
| `--workspace` | `-w` | No | Path to the agent workspace directory |
| `--external` | | No | Track a file **outside** the workspace (e.g. a project `AGENTS.md`). Currently supported for the `hermes` and `generic` runtimes. |
| `--allow-root <dir>` | | No | Bless a directory as an allowed root for `--external` adds (host-local policy, never archived). Usable on its own. |
| `--yes-external` | | No | Skip the interactive confirm for an `--external` add (only honored when the target is already under a pre-blessed root). |

For an in-workspace add the path must be an existing file inside the workspace; absolute paths, `..`-escapes, and the alf-managed sentinels (`.alf-include.json`, `.alf-sync-log.md`) are rejected. Tracked files are preserved byte-identically under `raw/{runtime}/` and written back on restore.

### External files (`--external`)

Some agents keep durable context outside the agent home — e.g. Hermes discovers `AGENTS.md` / `.cursorrules` from the project directory. `alf add --external <path>` tracks such a file, with guardrails:

- It must resolve under a directory you blessed with `alf add --allow-root <dir>`. Blessed roots are **host-local policy** (`~/.alf/external-roots`) and are never written into an archive — a restored list cannot bless new roots.
- A non-overridable **denylist** always rejects sensitive paths regardless of flags or roots: `~/.alf/**`, `~/.ssh/**`, `~/.aws/**`, `.env` / `*.pem` / `*.key` / `id_rsa*`, and runtime secret stores (`~/.hermes/.env`, …).
- Adding an external file requires a typed confirm; pass `--yes-external` to skip it **only** when the target is already under a pre-blessed root (so it is safe in agent-driven, non-interactive use).
- External files pack under a sanitized `raw/{runtime}/external/<name>`. On restore they are imported **inert** — visible but not re-packed on the next `alf sync` until you re-confirm them — so a hostile archive's external entries do nothing.

For safety, `alf export` / `alf sync` **re-validate the entire include list at export time**: any stored entry that no longer resolves inside the workspace (or that hits the denylist) is skipped and logged, never packed.

### JSON Output (success)

    {
      "ok": true,
      "added": true,
      "path": "notes.txt"
    }

`added` is `false` if the file was already tracked (idempotent).

---

## alf sync

Incremental sync to the cloud. First sync uploads a full snapshot; subsequent syncs upload deltas. Each later sync also gets the [approved edits](#approved-edits) of the agent and writes them into the workspace.

The branching is driven by exactly two inputs: `last_synced_sequence` from `~/.alf/state/{agent_id}.toml` (`None` ⇒ never synced; `Some(N)` ⇒ synced at sequence N), and whether `~/.alf/state/{agent_id}-snapshot.alf` exists on disk. See [how_alf_syncs.md](how_alf_syncs.md) for the full data model, branch table, and ephemeral-runtime corner cases.

**Credentials (Layer 4) sync incrementally.** Each delta carries credentials added/changed/removed since the last sync (diffed by credential `id`), so a credential added with `alf vault add` propagates on the next sync — not only at snapshot time.

**Tracked-file changes re-snapshot.** Arbitrary files added via [`alf add`](#alf-add) are opaque bytes the delta format can't carry, so when a tracked file (or the include list / sync log) changes, `alf sync` uploads a fresh full snapshot — a non-destructive rollover with a new sequence (prior history retained for point-in-time restore). Memory-only syncs still push efficient deltas. See [how_alf_syncs.md, Section 6.1](how_alf_syncs.md#61-re-snapshot-on-tracked-file-change-wp3).

**Upload size.** alf sends a snapshot or a delta of up to 4 MB (4,000,000 bytes) in the API request. A larger one goes through a presigned upload link.

### Usage

    alf sync -r <runtime> -w <workspace> [--all] [--recover] [--force-first-sync]

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `--runtime` | `-r` | No | `openclaw`, `zeroclaw`, `hermes`, or `generic` |
| `--workspace` | `-w` | No | Path to the agent workspace directory (default: the selected agent's mapped workspace) |
| `--agent` | | No | Alias-or-id of the agent to sync (global flag; falls back to `ALF_AGENT`, then the sole enabled agent — see [Agent selection](#agent-selection)). Syncing a disabled agent is refused (`agent_disabled`). |
| `--all` | | No | Sync every enabled agent sequentially, collecting per-agent results (never fail-fast). Conflicts with `--agent`. Emits one JSON object `{"ok":…,"all":true,"results":[…]}` and exits 1 when any agent failed. |
| `--recover` | | No | Re-pull the cloud-reconstructed base (snapshot + uncompacted deltas), overwriting any local base, then take the normal delta path against it. Repairs a **missing or diverged/"poisoned"** local base — the unattended self-heal for case E9. Effective whether or not a local base already exists (since 0.1.9; previously a no-op when a base was present). Non-destructive: the recovery changes no file of the workspace, and it replaces the base only after a successful cloud fetch. The approved edits come after the recovery, as in each sync. |
| `--force-first-sync` | | No | Allow a first sync (no local state) to proceed even when an agent with this ID already exists in the cloud. Overwrites cloud history with the current workspace. See [how_alf_syncs.md](how_alf_syncs.md) case E3 before using. |

Sync takes no vault-key flags: it carries the agent's ALF vault (Layer 4) into the snapshot verbatim — it is already AEAD-encrypted. See [`alf vault`](#alf-vault).

### JSON Output (success — delta)

    {
      "ok": true,
      "sequence": 5,
      "delta": true,
      "changes": {
        "creates": 2,
        "updates": 1,
        "deletes": 0,
        "credentials": { "creates": 1, "updates": 0, "deletes": 0 },
        "principals": { "creates": 1, "updates": 0, "deletes": 0 },
        "identity": true
      },
      "snapshot_path": "/home/user/.alf/state/a1b2c3d4-snapshot.alf",
      "private_memories_left_out": 0,
      "no_changes": false,
      "recovered": false,
      "edits": { "fetched": 0, "applied": 0, "needs_review": 0, "failed": 0, "deferred": 0, "reported": 0, "more": false, "items": [] },
      "agent": { "runtime_agent": "main", "alf_agent_id": "a1b2c3d4-…", "source": "sole_enabled" }
    }

`agent` reports which agent was synced and how it was selected (`flag`, `env`,
or `sole_enabled`). `edits` says what the sync did with the approved edits, see [Approved edits](#approved-edits). `private_memories_left_out` counts the ZeroClaw memories that stay on the host, see [private memories](#zeroclaw-private-memories-and-agent-files). `changes.creates/updates/deletes` count **memory** records. The per-layer fields are each omitted when that layer is unchanged: `credentials` (Layer 4) and `principals` (Layer 2) count create/update/delete **by id**, and `identity` (Layer 1) is a boolean. A tracked-file change instead produces a re-snapshot (`"delta": false`).

### JSON Output (success — no changes)

    {
      "ok": true,
      "sequence": 5,
      "delta": false,
      "snapshot_path": "/home/user/.alf/state/a1b2c3d4-snapshot.alf",
      "private_memories_left_out": 0,
      "no_changes": true,
      "recovered": false,
      "edits": { "fetched": 0, "applied": 0, "needs_review": 0, "failed": 0, "deferred": 0, "reported": 0, "more": false, "items": [] },
      "agent": { "runtime_agent": "main", "alf_agent_id": "a1b2c3d4-…", "source": "sole_enabled" }
    }

(`changes` is omitted entirely when there is no delta — it is never `null`.)

### JSON Output (success — recovered)

When `--recover` ran — a missing **or** diverged base was re-pulled from the cloud — the response carries `"recovered": true` so suspend logs and other automated callers can distinguish a recovered sync from a regular delta.

    {
      "ok": true,
      "sequence": 6,
      "delta": true,
      "changes": { "creates": 0, "updates": 0, "deletes": 0 },
      "snapshot_path": "/home/user/.alf/state/a1b2c3d4-snapshot.alf",
      "private_memories_left_out": 0,
      "no_changes": false,
      "recovered": true,
      "edits": { "fetched": 0, "applied": 0, "needs_review": 0, "failed": 0, "deferred": 0, "reported": 0, "more": false, "items": [] },
      "agent": { "runtime_agent": "main", "alf_agent_id": "a1b2c3d4-…", "source": "sole_enabled" }
    }

### JSON Output (`--all`)

    {
      "ok": false,
      "all": true,
      "results": [
        {
          "runtime_agent": "main",
          "alf_agent_id": "a1b2c3d4-…",
          "ok": true,
          "private_memories_left_out": 0,
          "sequence": 5,
          "no_changes": true,
          "edits": { "fetched": 0, "applied": 0, "needs_review": 0, "failed": 0, "deferred": 0, "reported": 0, "more": false, "items": [] }
        },
        {
          "runtime_agent": "research",
          "alf_agent_id": "b2c3d4e5-…",
          "ok": false,
          "error": "…",
          "code": "agent_id_drift",
          "hint": "…"
        }
      ]
    }

`no_changes` is absent when the sync uploaded something. `code` and `hint` are absent when the error has none.

### Approved edits

A person can edit an agent's memory in the web app. Such an edit waits at the service until it is approved and `alf sync` gets it. `alf sync` then writes it into the live workspace, uploads the change, and reports the result. Thus `alf sync` does not only read the workspace: it also changes the targets of approved edits. A head [`alf restore`](#alf-restore) does the same, but the next sync uploads the change. [how_alf_syncs.md, Section 6.4](how_alf_syncs.md#64-approved-edits) has each step.

`edits` in the output says what the sync did:

    "edits": {
      "fetched": 3,
      "applied": 1,
      "needs_review": 1,
      "failed": 1,
      "deferred": 0,
      "reported": 3,
      "more": false,
      "items": [
        { "edit_id": "0193f1c2-5d0e-7a40-9c1e-2f6b8d3a1e02", "status": "needs_review", "target_key": "e99ed6aa-a039-55cd-8845-9508c4208956", "reason": "the target changed after the edit was made" },
        { "edit_id": "0193f1c2-5d0e-7a40-9c1e-2f6b8d3a1e03", "status": "failed", "target_key": "0193a9e0-11aa-7b2c-8d3e-4f5a6b7c8d9e", "reason": "the workspace does not hold the target of the edit (0193a9e0-11aa-7b2c-8d3e-4f5a6b7c8d9e)" },
        { "edit_id": "0193f1c2-5d0e-7a40-9c1e-2f6b8d3a1e01", "status": "applied", "target_key": "15649895-9940-5036-8530-ecf254e41f90" }
      ]
    }

| Field | Meaning |
|---|---|
| `fetched` | The approved edits that the service returned. |
| `applied` | The workspace holds the edit, and a sync carried it. |
| `needs_review` | The target changed after the edit was made. alf wrote nothing. A person decides in the web app. |
| `failed` | alf cannot write the edit, or the export does not show it. |
| `deferred` | The store was busy, or a file changed at that moment. alf wrote nothing. The edit stays approved, and the next sync tries again. |
| `reported` | The results that the service took. This includes results of an earlier sync, so it can be higher than the other numbers. |
| `more` | `true`: more approved edits wait at the service. Run `alf sync` again. |
| `items` | One entry for each edit that `applied`, `needs_review`, `failed` and `deferred` count. `target_key` is the ID of the record or of the user profile, or the name of the identity block. A `deferred` edit has none, and a new record has none when it failed. `reason` says why an edit is not applied. No entry holds the text of an edit. |

- **`edits` is absent** in the first sync of an agent. It is also absent when the service does not know approved edits, or gave an error. An error is a message on stderr. The sync itself succeeds in each case.
- **An edit that is not applied does not change `ok` or the exit code.** Read `edits` to find it.
- **`alf sync --all`** has `edits` in the entry of each agent that synced.
- **With `--human`**, one line gives the numbers, and one line for each edit with a reason follows. alf prints nothing when there was no edit and no result:

      Approved edits: 1 applied, 0 need review, 1 failed, 0 deferred (2 reported)
        0193f1c2-5d0e-7a40-9c1e-2f6b8d3a1e05: the new text of a section must start with a level-2 heading (`## `)

  When more edits wait, a last line says `More approved edits wait. Run alf sync again.`
- **The status** is in [`alf help status`](#alf-help): results that the service does not have yet, and the time of the last check.

#### What each runtime can take

An edit changes only its target. All other text of the file and all other rows of the database stay the same. These rules apply to all runtimes:

- **Episodic records are read-only.** These are daily files, sessions and conversations. An edit of one fails.
- An edit fails when its file or database is read-only, or when its path has a symbolic link.
- The new text of a section starts with a level-2 heading (`## `) and has text below it. It has no second level-2 heading. Text before the first heading of a file is a record too, and needs no heading.
- A new record can have any text. Where the file splits at its headings, alf makes one section of the text. A text with no heading gets `## Note <date>`. The row `by_heading` of [Edits and new records](#edits-and-new-records) has the rules.
- The identity and the user profile take only a new text, not a delete. Their file must exist and must not be empty.
- alf writes no credentials, no configuration files and no files from [`alf add`](#alf-add). They are not targets of an edit.

**OpenClaw**

| Target | What alf writes |
|---|---|
| Section of `MEMORY.md`, `memory/gating-policies.md`, `memory/project-*.md` | Replaces or removes the section |
| Other memory file: `memory/procedures/*.md`, `memory/curated/*.md`, `memory/active-context.md`, other `memory/*.md` | Replaces or removes the file |
| New record | A section at the end of `MEMORY.md` |
| Identity | `SOUL.md`, `IDENTITY.md`, `AGENTS.md` |
| User profile | `USER.md` |
| Daily file `memory/YYYY-MM-DD.md` | Nothing: read-only |

**ZeroClaw**

| Target | What alf writes |
|---|---|
| Memory in `brain.db` | Changes or deletes the row |
| Section of `MEMORY.md` in the folder of the agent | Replaces or removes the section |
| Section of a file in `memory/`, when alf reads no `brain.db` | Replaces or removes the section |
| New record | A row in `brain.db` with the category `core`. For an agent with the Markdown backend, a section at the end of the `MEMORY.md` in its folder, which must exist. |
| Identity | `SOUL.md`, `IDENTITY.md`, `AGENTS.md`: in the folder of the agent, else in the install folder |
| User profile | `USER.md`, in the same folders |
| Memory with the category `episodic`, `conversation` or `daily`, daily file, session file | Nothing: read-only |
| Private memory of one person | Nothing: read-only, and not in the backup |
| Identity in the AIEOS format | Nothing. Change it in the AIEOS file. |

- **Vector search needs `zeroclaw memory reindex` after an edit.** An edit clears the embedding of the row, because it belongs to the old text. A new row has no embedding. The keyword search finds the new text at once. The vector search finds it only after `zeroclaw memory reindex` on the host. An agent with no embedding provider needs nothing.
- A file that several agents of the install share is read-only: an edit of one agent must not change another agent.
- A new record fails when `brain.db` does not exist, or when it does not know the agent yet. ZeroClaw makes both when the agent first uses its memory.
- When another program holds the lock of `brain.db` for more than 5 seconds, the edit is `deferred`.

**Hermes**

| Target | What alf writes |
|---|---|
| Entry of `memories/MEMORY.md` | Replaces or removes the entry |
| New record | An entry at the end of `memories/MEMORY.md` |
| Identity block `soul` | `SOUL.md` |
| User profile | `memories/USER.md` |
| Other identity blocks | Nothing: Hermes has no file for them |
| Session in `state.db` | Nothing: read-only |

- **Size limits.** Hermes limits both memory files. alf uses `memory.memory_char_limit` (default 2200 characters) and `memory.user_char_limit` (default 1375 characters) of `config.yaml`. An edit that makes a file longer than its limit fails, for example with `memories/MEMORY.md would have 2320 characters. The limit of Hermes is 2200 (memory.memory_char_limit)`. When a file is over its limit already, an edit that makes it shorter works.
- **An entry that the agent changed gives `failed`, not `needs_review`.** An entry has no heading and no ID of its own, so alf cannot find it after a change.
- Hermes separates its entries with a line that has only the character U+00A7. The new text of an entry must not have such a line.
- A file can have several level-2 headings and no such line. It is then one entry for Hermes, but several records for alf. alf cannot change one of these records.
- Hermes shows the new text when it loads its memory again, for example in the next session.

**Generic.** The map file says what alf can change, and which source takes new records. See [Edits and new records](#edits-and-new-records).

### JSON Output (error — sequence conflict)

    {
      "ok": false,
      "code": "sync_upload_failed",
      "error": "Sequence conflict: your local state is at sequence 3 but the server is at 5. Pull the latest changes first:\n  alf restore -r <runtime> -w <workspace> --agent a1b2c3d4-…",
      "hint": "another host advanced this agent's cloud state; run the 'alf restore' command shown in the error to pull the latest state, then re-run alf sync — a plain retry hits the same conflict"
    }

The same error comes when the last `alf sync` on this host stopped during its upload. If no other host syncs the agent, run `alf sync --recover` instead: see [how_alf_syncs.md, Section 6.4](how_alf_syncs.md#64-approved-edits).

### JSON Output (error — local base missing)

When `last_synced_sequence` is set but `{agent_id}-snapshot.alf` is absent, the sync bails by default rather than silently re-uploading the workspace as a fresh snapshot.

    {
      "ok": false,
      "error": "Local delta base missing at /home/user/.alf/state/a1b2c3d4-snapshot.alf (state says last synced at sequence 5). Run `alf sync --recover -r openclaw -w /home/user/.openclaw/workspace` to pull the cloud snapshot and rebuild the base. See docs/how_alf_syncs.md (case E4) for details.",
      "hint": "See docs/how_alf_syncs.md (case E4) for the recovery procedure."
    }

### JSON Output (error — agent already registered, first sync)

When a first sync (no local state) is attempted but `register_agent` returns 409 (the cloud already has an agent with this ID), the sync bails by default to avoid overwriting cloud history.

    {
      "ok": false,
      "error": "Agent a1b2c3d4-... already exists in the cloud (latest_sequence = 7), but no local sync state was found at ~/.alf/state/. Refusing to upload as first sync to avoid overwriting cloud history. Either run `alf restore -r openclaw -w <workspace> --agent a1b2c3d4-...` first to hydrate state, or pass --force-first-sync to overwrite the cloud agent with the current workspace. If this is a different agent, it needs an ID of its own. See docs/how_alf_syncs.md (case E3).",
      "hint": "See docs/how_alf_syncs.md (case E3) before using --force-first-sync."
    }

### Error Codes

| Code | HTTP | Meaning | Fix |
|---|---|---|---|
| `auth_failed` | 401/403 | Bad or revoked API key rejected by the service | `alf login --key <new-key>` |
| `subscription_denied` | 402 | Subscription/agent limit reached at registration | Upgrade at agent-life.ai |
| `sync_base_unreadable` | — | Local base snapshot exists but cannot be read | `alf sync --recover` to re-pull the base from the cloud |
| `workspace_missing` | — | The `-w` workspace path does not exist | Pass the correct workspace path |
| `agent_busy` | — | Another process (MCP server / watch loop) holds the agent lock | Retry after the concurrent operation finishes |
| `agent_id_drift` | — | Workspace `.alf-agent-id` disagrees with the mapping (fails closed, pre-network) | Investigate; see [Agent selection](#agent-selection) |
| `agent_selection_ambiguous` / `no_agents` / `agent_not_found` / `agent_disabled` | — | Agent-selection failures | Pass `--agent <alias-or-id>`; see `alf agents` |
| `registration_failed` | — | First-sync agent registration failed | See the error message |
| `sync_upload_failed` | — | Other upload failures (catch-all) | See the error message |

Errors without a matching class (e.g. the already-registered message
above) keep the two-field `{error, hint}` shape —
see [Error JSON](#error-json) for the full `code` registry.

---

## alf restore

Download a snapshot (plus uncompacted deltas) from the service and import into a workspace.

**Credentials:** Records the agent added with `alf vault add` are restored to the ALF vault (`~/.alf/vault/<alf-agent-id>/credentials.json`) as-is — encrypted, no key needed. A vault key is needed only to decrypt **legacy** archives whose Layer 4 came from a runtime keystore; see [Vault key flags](#vault-key-flags).

### Usage

    alf restore -r <runtime> -w <workspace> [--agent <alias-or-id>] [--at-sequence <N>] [--vault-key-file …]

### Modes

- **Head restore (default)**: pulls the latest snapshot and all subsequent deltas, merges them, writes the merged base to `~/.alf/state/{agent-id}-snapshot.alf`, updates `~/.alf/state/{agent-id}.toml`, and imports into the workspace. After this, `alf sync` resumes against the freshly restored base. The restore then writes the [approved edits](#approved-edits) of the agent into the workspace. It does not upload them: the next `alf sync` does, and it reports the results.

- **Point-in-time preview** (`--at-sequence N`): materializes the agent as it looked after sequence `N` into `~/.alf/preview/{agent-id}/seq-{N}/`. **Neither the live workspace nor `~/.alf/state/` is touched** — the sync cursor stays at head, so `alf sync` afterwards works as if the preview never happened, and no follow-up restore is needed. *(Before v1.1.0 the preview overwrote the workspace.)* The preview directory is created `0700`, pruned to the 3 newest per agent, and expires after 24 h; `alf purge` removes an agent's previews outright. See [`docs/how_alf_syncs.md`](how_alf_syncs.md) for the rationale.

  **Credentials in a preview:** the live vault (`~/.alf/vault/{agent-id}/credentials.json`) is **never** written — the historical Layer 4 lands inside the preview directory as `.alf-restored-credentials.json` (mode `0600`), so inspecting an old sequence cannot drop credentials added since it or reinstate a pre-rotation secret. A preview also does **not** decrypt unless `--with-credentials` is passed.

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `--runtime` | `-r` | No | `openclaw`, `zeroclaw`, `hermes`, or `generic` |
| `--workspace` | `-w` | No | Path to the target workspace directory (default: the selected agent's mapped workspace) |
| `--agent` | | No | Alias-or-id (global flag; the `-a` short form was removed). An unmapped UUID is used verbatim; see [Agent selection](#agent-selection). |
| `--with-credentials` | | No | Point-in-time previews only: also decrypt Layer 4 into the preview directory. Off by default. The live vault is never written by a preview either way. |
| `--at-sequence` |  | No | Restore at point-in-time sequence `N`. Read-only preview; `~/.alf/state/` is not modified. |
| `--dry-run` | | No | Preview the files that would be written; touches neither the workspace nor `~/.alf/state/` |
| `--mode` | | No | Memory restore mode for a live per-agent store (ZeroClaw brain.db): `total` (exact, default) or `merge` (keep local-only rows) |
| `--vault-key-file` | | No | See [Vault key flags](#vault-key-flags); needed only to decrypt legacy archives into the runtime |
| `--vault-key-env` | | No | |

### JSON Output (success, head restore)

    {
      "ok": true,
      "agent_id": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
      "agent_name": "Atlas",
      "sequence": 5,
      "runtime": "openclaw",
      "memory_records": 47,
      "workspace": "/home/user/.openclaw/workspace",
      "preview": false,
      "warnings": ["The workspace also holds 1 approved edit(s) from after the restored sequence. The next alf sync uploads and reports them."]
    }

`warnings` is absent when there is none.

### JSON Output (success, point-in-time preview)

    {
      "ok": true,
      "agent_id": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
      "agent_name": "Atlas",
      "sequence": 3,
      "runtime": "openclaw",
      "memory_records": 42,
      "workspace": "/home/user/.alf/preview/a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d/seq-3",
      "preview": true,
      "at_sequence": 3,
      "preview_path": "/home/user/.alf/preview/a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d/seq-3",
      "warnings": []
    }

### JSON Output (error, --at-sequence exceeds latest)

    {
      "ok": false,
      "error": "restore failed with status 400 Bad Request: {\"error\":\"up_to_sequence 99 exceeds agent's latest sequence 5\"}"
    }

---

## alf agents

List the `[[agents]]` mapping (the agents `alf check` discovered in this install) joined with each agent's sync state, and enable/disable agents for sync. Discovery never flips `enabled` — this command is the explicit switch. Disabling keeps the cloud archive and the local state under `~/.alf/state/`; enabling does not call the service (registration stays lazy, on the agent's first `alf sync`).

### Usage

    alf agents                              # list every runtime's rows (default)
    alf agents enable <agent>               # alias or alf agent id, any runtime
    alf agents disable <agent>
    alf agents -r <runtime> enable <agent>  # scope to one runtime

Without `-r`, the list spans every runtime and `enable`/`disable` resolve the name across all runtimes; an alias mapped for more than one runtime is `agent_selection_ambiguous` and needs `-r`.

### JSON Output (list)

    {
      "ok": true,
      "mapping_path": "/home/user/.alf/config.toml",
      "agents": [
        {
          "runtime": "openclaw",
          "runtime_agent": "main",
          "alf_agent_id": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
          "workspace": "/home/user/.openclaw/workspace",
          "enabled": true,
          "last_synced_sequence": 5,
          "last_synced_at": "2026-06-30T12:00:00+00:00",
          "snapshot_exists": true
        }
      ]
    }

The top-level `runtime` key appears only when `-r` filters the list. An empty mapping is an error (`no_agents`) pointing at `alf check`. `enable`/`disable` are idempotent and output `{"ok":true,"runtime":…,"runtime_agent":…,"alf_agent_id":…,"enabled":…}` (enable adds a `note` about lazy registration); an unknown selector is `agent_not_found` listing the known aliases.

---

## alf purge

Remove all cloud-backed snapshot and delta blobs for an agent and delete the agent registration on the service (`DELETE /v1/agents/:id`). Does not modify files under the workspace. Deletes `~/.alf/state/{agent-id}.toml`, `~/.alf/state/{agent-id}-snapshot.alf` and `~/.alf/state/{agent-id}.edits.json`, so the next `alf sync` uploads a full snapshot again. It also deletes the point-in-time previews of the agent.

The service also deletes the history of the agent and its edits, with the approved edits that wait. For a hosted agent, it destroys the runtime of the agent too. See [Decommissioning an agent](#decommissioning-an-agent) and [Remove old private memories from the cloud](#remove-old-private-memories-from-the-cloud).

### Usage

    alf purge -r <runtime> -w <workspace> [--agent <alias-or-id>]

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `--runtime` | `-r` | No | `openclaw`, `zeroclaw`, `hermes`, or `generic` |
| `--workspace` | `-w` | No | Path to the agent workspace directory (validated; not modified) |
| `--agent` | | No | Alias-or-id (global flag; the `-a` short form was removed). See [Agent selection](#agent-selection). |

### JSON Output (success)

    {
      "ok": true,
      "agent_id": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
      "deleted": true,
      "objects_removed": 123
    }

---

## alf import

Import an `.alf` archive into a framework workspace.

**Credentials:** Records tagged `alf-vault` (added via `alf vault add`) are written to `~/.alf/vault/<alf-agent-id>/credentials.json` as-is — encrypted, no key needed; inspect them later with `alf vault list` / `decrypt`. A vault key decrypts **legacy** archives whose Layer 4 came from a runtime keystore and writes those secrets into runtime auth storage; without it, those rows are reported in `warnings`. Metadata-only (`<not-exported>`) rows are skipped.

### Usage

    alf import -r <runtime> -w <workspace> <alf-file> [--vault-key-file …]

### Flags

| Flag | Short | Required | Description |
|---|---|---|---|
| `--runtime` | `-r` | No | `openclaw`, `zeroclaw`, `hermes`, or `generic` |
| `--workspace` | `-w` | No | Path to the target workspace directory |
| `--mode` | | No | Memory restore mode for a live per-agent store (ZeroClaw brain.db): `total` (exact, default) or `merge` (keep local-only rows) |
| `--vault-key-file` | | No | See [Vault key flags](#vault-key-flags) |
| `--vault-key-env` | | No | |

### Positional Arguments

| Argument | Description |
|---|---|
| `<alf-file>` | Path to the `.alf` archive to import |

### JSON Output (success)

    {
      "ok": true,
      "workspace": "/home/user/.openclaw/workspace",
      "agent_name": "Atlas",
      "memory_records": 47,
      "identity_imported": true,
      "principals_count": 1,
      "credentials_count": 3,
      "warnings": []
    }

---

## alf validate

Validate an `.alf` or `.alf-delta` file against the ALF JSON schemas.

### Usage

    alf validate <alf-file> [--strict-crypto]

### Positional Arguments

| Argument | Description |
|---|---|
| `<alf-file>` | Path to the `.alf` or `.alf-delta` archive to validate |

### Flags

| Flag | Required | Description |
|---|---|---|
| `--strict-crypto` | No | Credential records with `algorithm: "none"` (legacy metadata-only) or unknown algorithms become **errors** instead of warnings |

### JSON Output (success — valid)

    {
      "ok": true,
      "valid": true,
      "errors": [],
      "warnings": []
    }

### JSON Output (success — validation findings)

    {
      "ok": true,
      "valid": false,
      "errors": [
        { "path": "manifest.format_version", "message": "Missing required field" }
      ],
      "warnings": [
        { "path": "memory/2026-Q1.jsonl[3].memory_type", "message": "Unknown enum value: 'custom_type'" }
      ]
    }

---

## alf vault

Manage the agent's **ALF vault** — a runtime-neutral `CredentialsDocument` of per-record AEAD-encrypted credentials. The vault is the agent's own, explicit store; `alf sync` carries it into an `.alf` archive as Layer 4. **`alf vault list`** and **`alf vault delete`** do **not** need the vault key (they operate on plaintext descriptor fields only).

**Per-agent paths (WP1).** Vault and key are scoped by agent:

| File | Path |
|---|---|
| Vault | `~/.alf/vault/<alf-agent-id>/credentials.json` |
| Default key (openclaw/zeroclaw/hermes) | `~/.<runtime>/state/<alf-agent-id>/.alf-vault-key` |
| Key (generic — auto-generated by `alf mcp serve`, no plain-CLI default) | `~/.alf/vault-keys/<alf-agent-id>.key` |

The agent scope resolves like every other command: `--agent <alias-or-id>` → `ALF_AGENT` → the sole enabled `[[agents]]` row. Commands that consult a default vault path **stop and ask** (`agent_selection_ambiguous`) when several agents are enabled; commands given an explicit `--in` don't. Hosts with an empty mapping keep the legacy install-scoped paths (`~/.alf/vault/credentials.json`, `~/.<runtime>/state/.alf-vault-key`).

**Legacy migration.** The first vault/sync/export/import/restore/check on an upgraded install moves the pre-multi-agent vault and key to the per-agent layout automatically when the owner is unambiguous (sole enabled agent). Anything ambiguous — several enabled agents, all-disabled rows, another runtime's legacy key — blocks with `vault_migration_blocked` and the exact remedy; `alf vault migrate --agent <alias-or-id>` is the explicit escape hatch. Ciphertext moves verbatim; no key is needed.

### Subcommands

| Subcommand | Purpose |
|---|---|
| `alf vault keygen` | Generate a random 32-byte key (`--out FILE` or `--stdout`; `--force` to overwrite) |
| `alf vault add` | Encrypt a credential and append it to the agent's vault; requires vault key |
| `alf vault encrypt` | Read a `VaultPayload` JSON from `--in` / stdin (or a raw secret string); emit one `CredentialRecord` JSON on stdout |
| `alf vault decrypt` | Decrypt one selected record from the agent's vault (or `--in` file / `.alf`); requires vault key; refuses non-TTY stdout without `--yes-insecure` |
| `alf vault list` | Print plaintext descriptors for all records (no key) |
| `alf vault delete` | Remove one record by `--id` / `--label` / `--service` (no key); `--out` to write elsewhere |
| `alf vault rotate-key` | Re-encrypt every record under a new key (crash-safe; see below) |
| `alf vault migrate` | Move a legacy install-scoped vault/key to the per-agent layout (`--agent` to pick the owner, `--dry-run` to preview) |

### `alf vault add`

    alf vault add -r <runtime> -s <service> [-t <type>] [-u <username>] \
      [--secret VALUE | --secret-file FILE | --secret-json FILE] \
      [--label …] [--description …] [--tag …] [--field k=v] [--update] [--in FILE]

Encrypts a credential under the resolved vault key and appends a `CredentialRecord` to the vault. The default target is the selected agent's `~/.alf/vault/<alf-agent-id>/credentials.json`; `--in` overrides it. `--type` / `-t` defaults to `account`. Every record is tagged `alf-vault`. The vault document is written atomically (temp + rename), so a crash can never truncate it.

The secret comes from `--secret`, `--secret-file`, stdin, or `--secret-json` — a JSON object whose `user`/`username`/`email` and `password`/`token`/`bot_token`/`secret` fields are mapped automatically (handy for runtime config blobs); other keys fold into the encrypted payload. `--update` upserts by label so re-running is safe.

JSON output: `{ "ok", "id", "service", "label", "updated", "written_to", "total" }`.

### `alf vault encrypt`

    alf vault encrypt -r openclaw -s <service> [-t <credential_type>] [--description …] [--label …] [--tag …] [--capability …] [--in FILE]

Requires a resolved vault key. `--type` / `-t` defaults to `custom`. `--agent-id` overrides the UUID embedded in the record (default: the selected agent, else the nil UUID for ad-hoc use).

### `alf vault decrypt`

Exactly one of `--id`, `--label`, or `--service` must match a single record. Defaults to the selected agent's vault; `--in` reads any credentials.json or `.alf` archive.

### `alf vault delete`

Exactly one selector; mutates the credentials document on disk (or `--out`). Defaults to the selected agent's vault.

### `alf vault rotate-key`

    alf vault rotate-key [-r <runtime>] [--in FILE] [--new-key-file PATH | --new-key-out PATH] [--force] [old-key flags]

Decrypts every record under the **old** key (resolved with the usual flag/default-file order) and re-encrypts under a **new** one — freshly generated by default, or `--new-key-file`. One record that fails to decrypt aborts the whole rotation with the files untouched (`vault_rotate_failed`); legacy metadata-only records (`algorithm: "none"`) pass through as `skipped_legacy`. `last_rotated_at` is stamped, record ids stay stable, and the next `alf sync` carries the re-encrypted Layer 4 as ordinary updates.

When the old key came from the agent's default key file, the generated key replaces it **in place, crash-safely**: the new key is written to `<keyfile>.new` first, then the vault is atomically rewritten, then the `.new` file is renamed over the key file — an interrupted run self-heals on the next invocation (`recovered: true`). Otherwise pass `--new-key-out PATH` (or `--new-key-file`), or the command refuses with `vault_rotate_no_destination`. Key material is never printed; the JSON carries fingerprints only.

**Point-in-time restores of pre-rotation sequences always need the old key** — keep a copy until you no longer need that history.

JSON output: `{ "ok", "vault", "agent_id", "rotated", "skipped_legacy", "old_fingerprint", "new_fingerprint", "new_key_written_to"?, "recovered"?, "next" }`.

### `alf vault migrate`

    alf vault migrate [-r <runtime>] [--agent <alias-or-id>] [--dry-run]

Runs the legacy → per-agent migration explicitly. Without `--agent` it applies the same automatic decision the implicit triggers use (sole enabled agent, blocked otherwise); `--agent` is the human decision that resolves an ambiguous install. `--dry-run` reports the decision without writing. A diverged pair (both the legacy and the per-agent file exist with different contents) always blocks — inspect both with `alf vault list --in <path>` and move one manually.

JSON output: `{ "ok", "dry_run"?, "migrated_vault"?, "migrated_key"?, "agent_id"?, "blocked"?, "hint"? }`.

See [vault-key-management.md](vault-key-management.md) for key storage conventions (OpenClaw, ZeroClaw, `ALF_VAULT_KEY`, fly.io).

---

## alf help

Show explorable help topics and environment status.

### Usage

    alf help [topic]

### Topics

| Topic | Description |
|---|---|
| *(none)* | Overview: commands, file locations, current status summary |
| `status` | Full environment and service reachability (JSON by default) |
| `files` | Directory layout and file locations |
| `troubleshoot` | Common issues and fixes |
| *(command name)* | Delegated per-command help: `export`, `import`, `sync`, `restore`, `purge`, `validate`, `vault`, `login`, `check`, `agents` |

The `--json` flag on `alf help status` is still accepted for backward compatibility but is a no-op (JSON is already the default).

### JSON Output (`alf help status`)

    {
      "config_path": "/home/user/.alf/config.toml",
      "config_exists": true,
      "api_key_set": true,
      "state_dir": "/home/user/.alf/state",
      "state_dir_exists": true,
      "service_reachable": true,
      "agents": [
        {
          "agent_id": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
          "last_synced_sequence": 5,
          "last_synced_at": "2026-03-14T10:30:00Z",
          "snapshot_exists": true,
          "edits": {
            "unreported_results": 0,
            "last_checked_at": "2026-03-14T10:30:00.454365830Z"
          }
        }
      ],
      "agent_service_status": [
        {
          "agent_id": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
          "online": true,
          "name": "Atlas",
          "server_latest_sequence": 5,
          "error": null
        }
      ]
    }

`edits` gives the state of the [approved edits](#approved-edits) on this host. `unreported_results` counts the results that the service does not have yet: the next sync sends them. `last_checked_at` is the time when the service last answered a request for approved edits, and `null` when it never did. With `--human`, a line for the agent gives the number of results that wait, when there are any.

---

## alf mcp serve

Run a stdio [MCP](https://modelcontextprotocol.io) (Model Context Protocol) server inside the `alf` binary so an MCP-capable agent host can drive ALF by tool call instead of shelling out. The host spawns the process, speaks JSON-RPC 2.0 on stdin/stdout, and terminates it (stdin close → SIGTERM → SIGKILL) when the session ends. **The protocol owns stdout** — every diagnostic goes to stderr. Once configured, a background [watch loop](#the-watch-loop) auto-syncs changes at zero token cost; the agent configures once and monitors by query.

Protocol posture: built on rmcp, declares revision `2025-11-25`, and echo-negotiates any known revision (2024-11-05 through the 2026-07-28 RC); a client announcing a revision the server does not know negotiates down to `2025-11-25` rather than failing the handshake, so one binary interoperates with clients on every revision — including ones newer than itself. Every tool returns typed `structuredContent` **and** the same JSON as a text block, so both modern and pre-2025-06-18 clients get the identical payload the CLI prints.

### Usage

    alf mcp serve -r <runtime> [-w <workspace>] [--agent <alias-or-id>]

`-r/--runtime` is `openclaw`, `zeroclaw`, `hermes`, or `generic` (falls back to `[defaults] runtime`). `-w/--workspace` is required for `generic` (the adapter has no discovery); the supported runtimes resolve it from the agent's `[[agents]]` mapping row or `[defaults] workspace`. `--agent` is the global selector — **a server should always pin one agent explicitly** (see [Environment contract](#environment-contract)).

### Tool surface (v1)

13 tools. Each maps to the same inner seam its CLI command uses — the server is a fourth *caller* of the sync machinery, never a second implementation.

| Tool | CLI equivalent | What it does |
|---|---|---|
| `alf_status` | `alf help status` | Config, per-agent service status, **plus** the live watch-loop stanza (active flag, per-source last tick / dirty count / backoff) and last sync outcome. The agent's one monitoring query. |
| `alf_check` | `alf check` | Full pre-flight diagnostics (also runs discovery for supported runtimes). |
| `alf_sync` `{recover?}` | `alf sync [--recover]` | Incremental sync; registers on first call (sets the dashboard runtime chip). Writes the [approved edits](#approved-edits) into the workspace. Emits progress. |
| `alf_restore` `{at_sequence?, dry_run?, mode?}` | `alf restore` | Head restore, point-in-time preview (read-only w.r.t. the sync cursor), dry-run listing. Pauses the watch loop. |
| `alf_export_dry_run` | `alf export --dry-run` | The what-would-sync preview; writes nothing. |
| `alf_track` `{path, external?}` | `alf add` | Add a file to the include list; idempotent. `--allow-root` blessing stays CLI-only. |
| `alf_configure` `{operation: "replace"\|"merge", body}` | *(none)* | Generic runtime only: validated read-modify-write of `.alf-map.json` (`replace` writes `body` whole; `merge` deep-merges it). |
| `alf_vault_add` `{service, secret, …}` | `alf vault add` | Encrypt + upsert a credential (auto-keygens the vault key on first use; returns a fingerprint, never bytes). |
| `alf_vault_list` | `alf vault list` | Plaintext descriptors only; no key touched. |
| `alf_vault_delete` `{by: "id"\|"label"\|"service", value}` | `alf vault delete` | Descriptor-level delete via a discriminated selector; recoverable via point-in-time restore. |
| `alf_agents_list` | `alf agents list` | Mapping rows + per-agent sync state. |
| `alf_watch_set` `{default_interval?, per_source?, tracked_files_interval?, pause?}` | *(none)* | Steer the [watch loop](#the-watch-loop): cadence knobs (clamped) and pause/resume. |
| `alf_docs` `{topic}` | `alf help <topic>` | Progressive-disclosure docs (this reference + `how_alf_syncs`), instead of 20 more tools. |

**Deliberately not tools** — destructive or trust-boundary ceremonies an agent must not self-serve. The tool that would need them returns an error whose hint routes to `alf_docs` and the human CLI: `alf purge`, `alf sync --force-first-sync`, `alf vault rotate-key`, `alf vault decrypt`, `alf login`, and external-root blessing (`alf add --allow-root`). `alf_agents_set` (enable/disable from inside a session) is deferred to v1.2 — until then run one server per agent, or toggle with the CLI.

### Environment contract

Secrets and identity are set in the server's environment **before the model runs its first turn**, so they never transit model context.

| Variable | Required | Purpose |
|---|---|---|
| `ALF_API_KEY` | yes¹ | Service API key. `alf login` writes it to `~/.alf/config.toml`; the env var is the **fallback** when the config file has no key (a key in the file wins). |
| `ALF_API_URL` | yes¹ | Service base URL (or `[service] api_url` in the config). |
| `ALF_AGENT` | **strongly** | Pins the agent (selector precedence `--agent` ≻ `ALF_AGENT` ≻ sole-enabled). A long-lived server **must** pin explicitly — "sole-enabled" silently breaks the moment a second agent is enabled. |
| `ALF_HOME` | no | Overrides the `~/.alf` base (config, state, vault) and `~/.{runtime}` — a stable anchor when the host rewrites `$HOME`. |

¹ or its config-file equivalent. The **workspace is pinned by `-w` in the server's `args`, not by an environment variable** (there is no `ALF_WORKSPACE`).

### The watch loop

The loop is what makes MCP mode token-free (design §11). It marks a source dirty on a filesystem event plus a bounded recursive polling fingerprint (editors, DB engines, descriptor exhaustion, and unavailable notify backends can evade inotify), debounces to the interval, captures safely (v1 captures raw bytes once the source has been quiet for the debounce window — a SQLite store gets NO exemption and waits out the same window; `VACUUM INTO`-based row extraction is reserved for v2), then calls the same sync seam a tool call would. Polling honors the adapter watch surface and exclusions; an over-budget or unreadable tree is visible through `alf_status.watch.polling`, never silently treated as clean.

- **Intervals.** Memory/raw changes ride the delta channel: floor **1 min**, ceiling **24 h**. A change to a tracked (`alf_track`) file triggers a **full-snapshot rollover** ([how_alf_syncs.md, Section 6.1](how_alf_syncs.md#61-re-snapshot-on-tracked-file-change-wp3)) batched on its own knob — floor **15 min**, default **1 h**. Both are validation-clamped; steer them with `alf_watch_set` or the map's `watch` block.
- **Approved edits.** The loop asks the service for [approved edits](#approved-edits) once in each default interval. The interval starts at the last sync or request. When edits wait, it runs one sync. `per_source` has no effect on this. A failed request does not park the loop: it asks again after the interval.
- **Catch-up on start.** On spawn the loop dirty-scans against the base snapshot, so anything changed while no server was alive syncs on the first tick. A crashed server, a rebooted machine, and a laptop closed for a week all resolve the same way: next session, first tick, one delta.
- **Crash-safe by SIGKILL.** The spec sanctions SIGKILL as normal shutdown, so mid-sync death is safe by construction: state writes are temp+rename atomic and the upload is sequence-CAS'd server-side, so a killed sync leaves either "old base + old state" (retry = the same delta) or "new state fully committed".
- **Park codes.** When auto-sync parks, `alf_status` reports one of `sync_first_sync_conflict`, `sync_conflict_unresolved`, `sync_missing_base_unresolved`, `sync_poisoned_base_unresolved`, `restore_incomplete`, `watch_parked`, `auth_failed`, `watch_panicked`, `lock_unavailable`. A successful manual `alf_sync` (or an `alf_watch_set` resume) clears the park, except `restore_incomplete`: re-run the head restore for its original workspace first.
- **No daemon mode.** The loop lives only as long as the host keeps the session alive (the MCP convention: the client owns the process). Host-independent cadence stays with the CLI + OS cron on user machines and the boot/shutdown hooks on cloud runtimes.

Per-host setup is in [MCP client configuration](#mcp-client-configuration); retiring an agent is in [Decommissioning an agent](#decommissioning-an-agent).

---

## MCP client configuration

One small config fragment per MCP-client dialect. Install `alf` (unchanged installer), run `alf login --key …` once, then point the host at `alf mcp serve` with the env above. **Pin `ALF_AGENT`** in every fragment.

### Claude Code (`.mcp.json`) — the reference host

```json
{
  "mcpServers": {
    "alf": {
      "command": "alf",
      "args": ["mcp", "serve", "-r", "generic", "-w", "/home/me/my-agent"],
      "env": { "ALF_AGENT": "acme-a1b2", "ALF_API_KEY": "alf_..." }
    }
  }
}
```

Tools surface under their plain names (`alf_sync`, `alf_status`, …). Claude Code respawns stdio servers per session automatically (catch-up-on-start covers the gap). Its **per-server timeout is a hard wall that progress notifications do not extend** — raise it for the first-sync / restore calls if your first snapshot is large.

### Hermes (`~/.hermes/config.yaml`)

```yaml
mcp_servers:
  alf:
    command: alf
    args: [mcp, serve, -r, hermes]
    env:                       # Hermes STRIPS inherited env from stdio children,
      ALF_AGENT: kleo-a1b2     # so declare every variable explicitly in the block
      ALF_API_KEY: "alf_..."
      ALF_API_URL: "https://api.agent-life.example/v1"
      ALF_HOME: "/home/agent"     # the HOME BASE — alf appends .alf itself; do NOT point at ~/.alf
```

Tools surface as `mcp_alf_*` (`mcp_alf_alf_sync`). Because Hermes strips the environment, the variables above are **required in the block** — an inherited `ALF_API_KEY` will not reach the child.

### ZeroClaw (`mcp_bundles` — one server entry per agent)

```toml
[mcp]
deferred_loading = false           # global, not per-server; false (the default) = eager

[mcp_servers.alf-kleo-a1b2]
command = "alf"
args = ["mcp", "serve", "-r", "zeroclaw"]
[mcp_servers.alf-kleo-a1b2.env]
ALF_AGENT = "kleo-a1b2"
ALF_API_KEY = "alf_..."

[mcp_bundles.kleo-a1b2]            # grant it through that agent's single-server bundle
servers = ["alf-kleo-a1b2"]
```

Env is **per-server, not per-agent**, so a multi-agent host declares one `[mcp_servers.alf-<agent>]` per agent (design §7.W7). A server entry itself takes `transport`/`command`/`args`/`env` — `deferred_loading` is a **global** `mcp` setting, not a server field: leave it at its default `false` so the tools are live (and the watch loop starts) without an agent having to activate a stub first.

### Timeouts and respawn hygiene

- **Timeouts.** Codex defaults `tool_timeout_sec` to **60 s** per tool call; Claude Code's per-server timeout is a **hard wall** progress does not extend. Routine calls (delta sync, status, vault ops) finish in seconds; the two potentially long calls — the first `alf_sync` and `alf_restore` — emit progress and want the raised timeout. The heavy lifting (watch-loop syncs) never happens inside a tool call at all.
- **Respawn hygiene.** The MCP spec defines no auto-restart or reconnect for stdio servers. **Claude Code** respawns stdio servers per session automatically. **Claude Desktop** requires an **app restart after a server crash** — a known ecosystem limitation, not something the server can fix. Either way, catch-up-on-start means a respawn loses no data.

---

## The generic runtime map file (`.alf-map.json`)

The `generic` runtime has no built-in knowledge of a framework's layout: a `.alf-map.json` at the workspace root declares which files become memory records and how they are chunked, tagged, and dated. It is packed under `raw/generic/` (so it syncs, restores, and is inspectable in the Workspace tab). Edit it by hand, or from an MCP session with `alf_configure` (a validated read-modify-write).

### Schema

```jsonc
{
  "version": 1,
  "framework": "acme-agent",          // informational: prefixes source_runtime_version ("acme-agent/2.3.1"), may seed the display name; does NOT affect dispatch, paths, or ids
  "framework_version": "2.3.1",
  "identity_file": "IDENTITY.md",      // optional -> Layer 1 identity
  "memory_sources": [
    { "id": "journal",  "glob": "memories/*.md",    "memory_type": "episodic",
      "namespace": "daily",      "chunking": "by_heading",
      "timestamp": "filename_date",                  // filename_date | frontmatter:<key> | file_mtime
      "tags": ["hashtags"] },                         // "hashtags" | "static:<tag>" | "frontmatter:<key>"
    { "id": "knowledge","glob": "knowledge/**/*.md", "memory_type": "semantic",
      "namespace": "curated",    "chunking": "per_file", "timestamp": "file_mtime",
      "create_target": true },                        // optional: this source takes new records
    { "id": "howto",    "glob": "procedures/*.md",   "memory_type": "procedural",
      "namespace": "procedural", "chunking": "per_file", "timestamp": "file_mtime" },
    { "id": "brain",    "glob": "data/brain.db",     "memory_type": "semantic",
      "namespace": "curated",    "chunking": "sqlite_rows",   // one record per table row
      "sqlite": { "table": "memories",              // required for sqlite_rows
                  "id_column": "id",                 // stable primary key -> record id
                  "content_column": "content",       // the memory text
                  "timestamp_column": "updated_at",     // optional; else the .db mtime
                  "embedding_column": "embedding" } }   // optional; an edit sets it to NULL
  ],
  "watch": { "default_interval": "15m",
             "per_source": { "journal": "5m" },
             "tracked_files_interval": "1h" }
}
```

### Validation rules

The map is the dashboard-parity enforcement point. An invalid map is rejected atomically — the write never lands.

| Field | Rule |
|---|---|
| `memory_type` | Must be `episodic` / `semantic` / `procedural` for the dashboard filter chips. A non-canonical type is an **error** unless the source carries `"allow_noncanonical": true`, which downgrades it to a warning (and forfeits chip filtering). |
| `namespace` | `daily` / `curated` / `procedural` get chip filtering + grouping; anything else still exports but loses them — a **warning**, not an error. |
| `watch` intervals | Clamped: deltas to `[1 min, 24 h]`, `tracked_files_interval` to `[15 min, 24 h]`. Values above the floors are entirely yours. |
| `sqlite` block | Required when `chunking` is `sqlite_rows` (missing ⇒ **error**: "requires a `sqlite` block with table, id_column, and content_column"). Present on any other chunking ⇒ ignored, with a **warning**. |
| `sqlite` identifiers | `table`, `id_column`, `content_column`, `timestamp_column`, and `embedding_column` must be plain SQL identifiers (`[A-Za-z_][A-Za-z0-9_]*`) — they are interpolated into the SELECT, so anything else is a fail-closed **error**. |
| `create_target` | `true` or `false` (default). A target that cannot take new records is a **warning**: the sync works, and only new records fail. See [Edits and new records](#edits-and-new-records). |
| unknown fields | Preserved verbatim (forward-compatible). |

Globs use single-segment `*` (never crosses `/`) and whole-component `**` (`knowledge/**/*.md`); a mid-segment `**` (`dir/**.md`) is rejected, because glob semantics are an id-stability contract.

### Timestamp, tag, and chunking modes

- **`timestamp`** — `filename_date` (a `YYYY-MM-DD` filename → midnight UTC → `created_at` + `observed_at`); `frontmatter:<key>` (a YAML front-matter key); or `file_mtime` (`created_at` = mtime, no `observed_at`). `updated_at` is always the file mtime.
- **`tags`** — a list of directives: `hashtags` extracts `#word` tokens from the content; `static:<tag>` adds that literal tag to every record from the source; `frontmatter:<key>` reads tags from a YAML front-matter key. A bare literal string (e.g. `"kb"`) is rejected — write `static:kb`. The namespace is always added as a tag.
- **`chunking`** — `per_file` (the whole file is one record; `heading: null`, `line_start: 1`), `by_heading` (split on ATX level-2 `## ` headings, fence-aware), or `sqlite_rows` (see below). For the two text modes ids are content-addressed (UUIDv5 over `GENERIC_NS`), so an in-place body edit reconciles to the **same record id** (1 Update) while a heading rewrite is a delete+create. *Caveat for `per_file` on non-markdown files* (e.g. a `notes/*.txt` glob): the heading-based rescue pass cannot pair a rewritten record, so an in-place edit is a delete+create rather than 1 Update — prefer `by_heading`, or start the file with a `## ` line, if edit history matters.
- **`sqlite_rows`** — one record per row of `sqlite.table`, read read-only (a 5 s busy timeout waits out a short-lived writer; an absent table simply yields no records, so a lazy store never fails the export). The record id is a UUIDv5 over the matched **db file path + source id + table + the row's `id_column` value** — *not* the content — so an in-place row `UPDATE` keeps the id and reconciles to exactly **1 Update**; rows with equal primary keys in different files matched by the same glob stay distinct. Because the path is part of the identity, **moving or renaming a `.db` re-mints its rows' ids** (the same trade-off text sources make for renames). `timestamp_column` accepts RFC3339, SQLite's `YYYY-MM-DD HH:MM:SS`, or integer epoch seconds; unparseable values fall back to the file mtime with a counted warning. A NULL or duplicate `id_column` value is a hard export failure (silent row loss is worse than a loud stop). The `.db` and any `-wal`/`-shm` sidecars always travel verbatim under `raw/generic/` — a glob that also matches the sidecars is fine, they are preserved rather than parsed — so a same-runtime restore rewrites the database, not the rows.

### Edits and new records

alf can apply approved edits to a live generic workspace (`apply_edits`, Section 6.5 of the ALF specification). The map says where each record is:

| Record or block | What an edit changes |
|---|---|
| `by_heading` record | Its section. The new text starts with `## ` and has one such heading. |
| `per_file` record | The whole file. A delete removes the file. |
| `sqlite_rows` record | `content_column` of its row, in one transaction. A delete removes the row. |
| Record of an `episodic` source | Nothing: the edit fails. |
| Identity block `identity_profile` | The `identity_file`. |

All other bytes and rows stay the same. An edit fails, with a reason, when that is not possible, or when the file or the database is read-only or a symbolic link. alf waits up to 5 s for a locked database, then tries the edit again at the next sync.

The triggers and the foreign keys of a table run as usual, but alf keeps the edit only when they change nothing else than this:

| What a trigger or a foreign key changes | Edit |
|---|---|
| The row of the edit, for example its `updated_at` | Works |
| A full-text index (FTS4 or FTS5) or another virtual table | Works |
| Another row of the same table | Fails |
| Another ordinary table, for example a log table, or rows that `ON DELETE CASCADE` removes | Fails |

To prove this, alf reads the table, and each ordinary table that a trigger or a foreign key can write, before and after the write. This takes longer when such a table is large.

Set `embedding_column` when the table holds an embedding of the content. An edit sets it to NULL, because the embedding belongs to the old text. alf does not update an index that your agent keeps without a trigger, so your agent must bring it up to date.

**New records** go to the one source with `"create_target": true`. With no such source, a new record fails. The source must not be `episodic`. Its `chunking` says what alf adds:

| `chunking` | New record | Rule for the `glob` |
|---|---|---|
| `by_heading` | A section at the end of the file. A text that does not start with `## ` gets the heading `## Note <date>`. A text that would split into several records becomes one record: all its headings go one level down, and a level-1 heading at its start becomes the heading of the record. With a level-1 heading at any other place, they go down two levels. | It names one file, as in `MEMORY.md`. alf makes the file when it does not exist. |
| `per_file` | A new file. `curated-<edit ID>` takes the place of the `*`. | The file name has one `*`, as in `notes/*.md` or `notes/**/*.md`. The folder exists. |
| `sqlite_rows` | A new row with the ID and the content. | It names one database, which exists. |

For a new row, `id_column` must be the primary key of the table, alone. SQLite makes the value of an `INTEGER` key. A `TEXT` key gets the ID of the edit. Each other column gets its default, so the insert fails when a column is `NOT NULL` with no default.

### Worked example

`memories/2026-07-04.md`, mapped `{episodic, daily, by_heading, filename_date}`. Line-by-line (numbers are literal):

| Line | Content | Effect |
|---|---|---|
| 1 | `# Friday, July 4th, 2026` | H1-only preamble → **dropped** (empty-body rule) |
| 2 | *(blank)* | |
| 3 | `## Fixed the deploy pipeline` | section **A** heading |
| 4 | ` ```bash ` | opens a fence |
| 5 | `## this is not a heading` | fence content — **not** a boundary |
| 6 | ` ``` ` | fence close → A spans lines 3–6 |
| 7 | `## Blocked` | heading with an empty body → **dropped** |
| 8 | `## Standup notes` | section **B** heading |
| 9 | `Agreed to ship Friday. #planning` | → B spans lines 8–9 |

Three rules fire — the H1 preamble drops, the fenced `## this is not a heading` does not split, and the empty `## Blocked` drops — producing exactly **two** records:

| | A | B |
|---|---|---|
| content | lines 3–6 (incl. the `## Fixed…` heading line and the fenced block) | lines 8–9 |
| `raw_source_format` | `{line_start:3, line_end:6, heading:"Fixed the deploy pipeline"}` | `{line_start:8, line_end:9, heading:"Standup notes"}` |
| tags | `["daily"]` | `["daily","planning"]` |
| `created_at` / `observed_at` | `2026-07-04T00:00:00Z` | `2026-07-04T00:00:00Z` |

Dashboard result: two Episodic cards titled by heading, `source: memories/2026-07-04.md`, dated "Jul 4". Later, an in-place edit of A's body reconciles to **1 Update, same id**; rewriting A's heading is delete+create.

---

## Decommissioning an agent

Retiring an agent is a deliberate human CLI operation — it is **not** an MCP tool (an agent must not be able to delete its own cloud history). There are two levels:

**Reversible — stop syncing, keep everything.** `alf agents disable <alias-or-id>` marks the agent ineligible for sync; the cloud archive and local state are untouched, and `alf agents enable` brings it back (registration stays lazy). A running MCP server pinned to a disabled agent parks at its next sync — `alf_status` shows park code `watch_parked` (the underlying sync error is coded `agent_disabled`).

**Irreversible — purge the cloud history.**

    # optional: capture a final local copy first
    alf export -r <runtime> -w <workspace> -o ./final-backup.alf

    alf purge -r <runtime> -w <workspace> --agent <alias-or-id>

> ⚠️ **`alf purge` executes immediately — there is no confirmation prompt.** It deletes every cloud snapshot/delta blob and the agent registration (`DELETE /v1/agents/:id`), then removes the local `~/.alf/state/{id}.toml`, `{id}-snapshot.alf` and `{id}.edits.json`. The history of the agent and its waiting edits are gone too. For a hosted agent, it also destroys the runtime. It does **not** touch workspace files and **never deletes the local vault** (`~/.alf/vault/{id}/credentials.json`) — re-syncing after a purge re-uploads a full snapshot, credentials included. The action is not recoverable from the cloud; the optional export above is your only rollback.

After a purge the mapping row remains (reported, not re-registered); the next `alf sync` for that agent is a fresh first sync.

---

## Error JSON

When any command fails, stdout contains a JSON error object:

    {
      "ok": false,
      "code": "agent_selection_ambiguous",
      "error": "descriptive error message",
      "hint": "suggested fix or next step"
    }

The `hint` field is omitted when there is no specific remediation to suggest.
The same error is also written to stderr for human visibility.

`code` is present for the machine-distinguishable failure classes:

- multi-agent (1.0.0): `agent_selection_ambiguous`, `agent_not_found`,
  `agent_disabled`, `no_agents`, `agent_id_drift`, `registration_failed`,
  `sync_upload_failed`
- vault (1.0.0): `vault_key_unresolved`, `vault_rotate_failed`,
  `vault_rotate_no_destination`, `vault_migration_blocked`
- v1.1: `agent_busy`, `auth_failed`, `subscription_denied`,
  `sync_base_unreadable`, `restore_incomplete`, `workspace_missing`, `path_denylisted`,
  `config_busy` — the first
  six are emitted by plain CLI `alf sync`/`alf restore` too, not only the MCP
  tools

Errors without a matching class keep the two-field shape.

---

## Configuration

### ~/.alf/config.toml

    [service]
    api_url = "https://api.agent-life.ai"  # API endpoint
    api_key = ""                            # Set via `alf login`
    # ca_file = "/etc/alf/site-ca.pem"      # Optional: more root certificates (PEM)

    [defaults]
    runtime = "openclaw"                    # Default --runtime value
    workspace = ""                          # Set via alf check discovery or manually

    [[agents]]                              # One row per discovered agent (alf check / first sync)
    runtime          = "openclaw"           # optional; defaults to [defaults].runtime
    runtime_agent    = "main"               # runtime alias
    # runtime_agent_id = "8423010b-…"       # optional; shared-store runtimes
    alf_agent_id     = "cfef1150-…"         # stable ALF identity — never edit
    workspace        = "/home/u/.openclaw/workspace"
    enabled          = true                 # the only field users edit (or use `alf agents`)

### Environment Variables

| Variable | Used By | Description |
|---|---|---|
| `ALF_HUMAN` | CLI | Set to `1` for human-readable output on stdout |
| `ALF_HOME` | CLI | Override the home base for `~/.alf` and the runtime homes (see [Environment variables](#environment-variables)) |
| `ALF_AGENT` | CLI | Agent alias-or-id when `--agent` is omitted |
| `ALF_API_KEY` | CLI | API key fallback when `service.api_key` is unset |
| `ALF_API_URL` | CLI | Service URL fallback when `service.api_url` holds the default URL or is unset |
| `ALF_CA_FILE` | CLI | PEM file with more root certificates when `service.ca_file` is unset |
| `ALF_VAULT_KEY` | CLI | Base64 vault key (default env var for [Vault key flags](#vault-key-flags)) |
| `ALF_INSTALL_DIR` | install.sh | Override install directory |
| `ALF_VERSION` | install.sh | Pin to a specific release tag |
| `ALF_RELEASE_URL` | install.sh | Override GitHub release base URL, for example to install from a self-hosted site (see [Install from a self-hosted site](#install-from-a-self-hosted-site)) |
| `ALF_BACKUP_URL` | install.sh | Override backup base URL (for testing) |
| `ALF_QUIET` | install.sh | Set to `1` to suppress stderr progress |

### Self-hosted site

A self-hosted site runs the service on your own hosts. Point alf at the API of the site in `~/.alf/config.toml`:

    [service]
    api_url = "https://api.site.example.com"
    ca_file = "/etc/alf/site-ca.pem"   # only for a private certificate authority

- `api_url` sets the service URL. `ALF_API_URL` applies only when the config holds the default URL `https://api.agent-life.ai`. This is the case when the file sets no `api_url`, or sets the default. Any other `api_url` in the file wins. An empty `ALF_API_URL` is ignored.
- `ca_file` names a PEM file with one or more root certificates. Set it when the certificate of the site comes from a private certificate authority. alf adds these certificates to its built-in roots. They apply to the API calls and to the presigned upload and download links. `ALF_CA_FILE` applies only when the file sets no `ca_file`. A `ca_file` in the file wins. An empty `ALF_CA_FILE` is ignored.
- If the CA file is missing, cannot be read, or holds no valid certificate, each command that calls the service fails. The error names the file.

A snapshot or a delta above 4 MB goes through a presigned link (see [alf sync](#alf-sync)). The agent host must therefore reach the host name in the presigned links too, not only the API host.

---

## Install

    curl -sSL https://agent-life.ai/install.sh | sh

The install script outputs JSON to stdout on completion:

    {"ok":true,"version":"v1.1.0","installed_version":"alf 1.1.0","path":"/usr/local/bin/alf","checksum_verified":true}

Exit codes: 0 success, 2 unsupported platform, 3 download failed, 4 checksum mismatch, 5 post-install verification failed.

### Install from a self-hosted site

A self-hosted site can serve the CLI and `install.sh` at `https://<site>/cli/`. Install from there on a host with no internet access:

    curl -fsSL https://<site>/cli/install.sh | ALF_RELEASE_URL=https://<site>/cli sh

With `ALF_RELEASE_URL` set, the installer reads these URLs under that base:

| URL | Content |
|---|---|
| `<base>/repos/agent-life/agent-life-adapters/releases/latest` | JSON with the `tag_name` of the release. The installer skips this call when `ALF_VERSION` is set. |
| `<base>/releases/download/<tag>/<file>` | The binary for the platform, for example `alf-linux-amd64` |
| `<base>/releases/download/<tag>/<file>.sha256` | The SHA-256 checksum of the binary |

The installer checks the checksum as for a normal install. If the site does not answer, the installer tries the backup at `https://agent-life.ai/releases/latest/`. With no internet access, this also fails, and the install stops with an error.

For a site certificate from a private certificate authority, give the CA file to curl both times:

    curl --cacert /etc/alf/site-ca.pem -fsSL https://<site>/cli/install.sh \
      | CURL_CA_BUNDLE=/etc/alf/site-ca.pem ALF_RELEASE_URL=https://<site>/cli sh

`--cacert` applies to the download of `install.sh`. `CURL_CA_BUNDLE` applies to the curl calls in the installer. It replaces the default CA bundle of curl, so the file must hold the site CA. Then set `ca_file` for alf itself (see [Self-hosted site](#self-hosted-site)).

---

## File Layout

    ~/.alf/
    ├── config.toml                         # API key, URL, defaults, [[agents]] mapping
    ├── config.lock                         # Cross-process config write lock
    ├── vault/
    │   ├── {alf_agent_id}/credentials.json # Per-agent encrypted vault (legacy installs: vault/credentials.json)
    │   └── ...
    ├── vault-keys/
    │   └── {alf_agent_id}.key              # Generic-runtime key, auto-generated by `alf mcp serve`
    ├── preview/
    │   └── {agent_id}/seq-{N}/             # Point-in-time restore previews (3 newest kept)
    └── state/
        ├── {agent_id}.toml                 # Sync cursor per agent
        ├── {agent_id}-snapshot.alf         # Last snapshot (delta base)
        └── {agent_id}.edits.json           # Results of approved edits that the service does not have yet

Per-agent vault keys for the supported runtimes live outside `~/.alf`, at
`~/.{openclaw|zeroclaw|hermes}/state/{alf_agent_id}/.alf-vault-key`
(the legacy install-scoped key was `~/.{runtime}/state/.alf-vault-key`).
