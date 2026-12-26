# How `alf sync` works

This is the canonical reference for how the ALF CLI synchronises an agent's
workspace with the cloud sync service. It documents the data model, the
happy path, and every reachable corner case — particularly the cases that
arise on **ephemeral runtimes** where the rootfs may have been wiped between
boots.

If you are debugging a production sync failure, jump straight to the
[Ephemeral-runtime cases](#8-ephemeral-runtime-cases-the-primary-failure-surface)
or the [Operator runbook](#11-operator-runbook).

## 1. Overview and vocabulary

| Term | Meaning |
| --- | --- |
| **Agent** | A persistent identity (a UUID) whose memory and context are tracked in the cloud. |
| **Workspace** | The directory the runtime reads and writes (e.g. `/config/.openclaw/workspace`). The live source of truth for the agent's state. |
| **Snapshot** | A complete `.alf` archive of the agent's state at a point in time. |
| **Delta** | An `.alf-delta` archive describing the *changes* since a base snapshot. |
| **Sequence** | A monotonically increasing `u64` assigned by the cloud service. The first snapshot is at sequence 0. Each later delta or snapshot gets the next number (see [Section 6](#6-cloud-side-semantics)). |
| **Local base** | A copy of the last successfully synced snapshot, kept under `~/.alf/state/{agent_id}-snapshot.alf`. Used as the base for computing the next delta. |
| **State file** | `~/.alf/state/{agent_id}.toml`. Records the sequence number of the last successful sync, plus informational metadata. |
| **Approved edit** | A change to a memory, an identity text, or the user profile. A person or a program makes it at the service. `alf` writes it into the workspace (see [Section 6.4](#64-approved-edits)). |
| **Edits file** | `~/.alf/state/{agent_id}.edits.json`. Holds the results of approved edits until the service has them. |

## 2. The model in one sentence

Per-agent sync state is one optional number — `last_synced_sequence: Option<u64>` — kept in the state file. The local base snapshot is a separate file. Branch decisions in `alf sync` are made by reading the sequence (primary input) and checking whether the base file exists on disk (secondary input). Nothing else gates control flow.

## 3. The two stores

There are two independent on-disk stores that `alf sync` cares about:

- **The workspace.** This is where the runtime stores everything the agent reads and writes — `SOUL.md`, `MEMORY.md`, daily logs, configuration, and so on. The workspace is the live, mutable source of truth for the agent's state. `alf` does not own this directory; the runtime does. `alf sync` changes it only to write an approved edit (Section 6.4).
- **The ALF state directory** at `~/.alf/state/`. This is `alf`'s private bookkeeping. It contains, per agent, a small TOML file with the last sync's sequence number, and a frozen `.alf` archive that records what the agent's state looked like at the moment of the last successful sync. The frozen archive is used purely as the base for computing the next delta — it is never the source the agent reads from.

These two stores are decoupled. The workspace can be mutated freely between syncs. Only `alf` changes the state directory: `alf sync`, `alf restore`, `alf purge`, and the watch loop of `alf mcp serve`.

## 4. Layout of `~/.alf/state/`

Each agent has two steady-state files. The edits file comes with the first answer about approved edits. A private transaction record exists only while a head restore is incomplete:

```
~/.alf/state/{agent_id}.toml                   ← state file
~/.alf/state/{agent_id}-snapshot.alf           ← local base snapshot
~/.alf/state/{agent_id}.edits.json             ← results of approved edits
~/.alf/state/{agent_id}.restore-inflight.json  ← temporary head-restore guard
```

A typical state file:

```toml
agent_id = "ee8c59c6-0424-4cd2-b89c-19d4609bbcdf"
last_synced_sequence = 7
last_synced_at = "2026-05-09T18:42:11Z"
```

`last_synced_sequence` is the sole sync-control variable. `last_synced_at` is **informational metadata**: written on every save, displayed by `alf help status`, and propagated into delta manifests as `base_timestamp`. It is **not read by any control flow** and exists only for human audit trails.

The edits file does not decide the sync mode either. [Section 6.4](#64-approved-edits) describes it. `alf purge` deletes it with the other files of the agent.

If the state file does not exist, the agent has never completed a sync (sequence is `None`). If the state file exists but the `-snapshot.alf` next to it is missing, the local base is incomplete — `alf sync` will refuse to push a delta until the base is reconstructed; see [`--recover`](#9-what---recover-does-and-does-not).

If `{agent_id}.restore-inflight.json` exists, a head restore began after staging a cloud archive but did not finish atomically pairing the live workspace with its new base and cursor. `alf sync` and `alf sync --recover` both fail closed with `restore_incomplete`; neither may export or upload from that uncertain workspace. Re-run the **head** restore against the workspace named in the record. The record moves from `importing` to `imported` after the adapter returns, then disappears only after the base and state file are durable. A restore invoked for a different workspace is refused: it cannot clear an interrupted restore elsewhere.

## 5. The happy path

```mermaid
sequenceDiagram
    participant Agent
    participant CLI as alf sync
    participant State as ~/.alf/state/
    participant Cloud as cloud service

    Note over CLI: Sync 1 (first ever)
    Agent->>CLI: alf sync
    CLI->>CLI: export workspace -> temp.alf
    CLI->>State: read state.toml -> not found, last_synced_sequence: None
    CLI->>Cloud: POST /agents (register)
    CLI->>Cloud: PUT /agents/{id}/snapshot (full)
    Cloud-->>CLI: { sequence: 0 }
    CLI->>State: write {id}-snapshot.alf
    CLI->>State: write {id}.toml { last_synced_sequence: Some(0) }

    Note over CLI: Sync 2 (delta)
    Agent->>CLI: alf sync
    CLI->>Cloud: GET /agents/{id}/edits/pending
    Cloud-->>CLI: approved edits (none here)
    CLI->>CLI: export workspace -> temp.alf
    CLI->>State: read state.toml -> Some(0), base.alf present
    CLI->>CLI: compute delta(prev_base, temp) -> N changes
    CLI->>Cloud: POST /agents/{id}/deltas?base_sequence=0
    Cloud-->>CLI: { sequence: 1 }
    CLI->>State: overwrite {id}-snapshot.alf with temp.alf
    CLI->>State: write {id}.toml { last_synced_sequence: Some(1) }

    Note over CLI: Sync 3 (no-op)
    Agent->>CLI: alf sync
    CLI->>Cloud: GET /agents/{id}/edits/pending
    Cloud-->>CLI: approved edits (none here)
    CLI->>CLI: export workspace -> temp.alf
    CLI->>CLI: compute delta(prev_base, temp) -> 0 changes
    CLI-->>Agent: ok, no_changes: true
```

## 6. Cloud-side semantics

The CLI talks to these endpoints. The first three are in [`agent-life-service/lambda-snapshot-sync/src/handlers.rs`](../../agent-life-service/lambda-snapshot-sync/src/handlers.rs):

- `PUT /v1/agents/:id/snapshot` (and the presigned variant) — uploads a full snapshot. The first snapshot of an agent gets sequence 0. Each later snapshot gets a sequence of its own, `latest_sequence + 1`, as a delta does. The server then sets `latest_sequence` and `latest_snapshot_seq` to that value.
- `POST /v1/agents/:id/deltas?base_sequence=N` — pushes a delta. The server validates the base sequence, writes the delta at `latest_sequence + 1`, and advances `latest_sequence`.
- `GET /v1/agents/:id/restore` — returns the latest snapshot URL plus all deltas with `sequence > latest_snapshot_seq`. The CLI merges these into a complete archive locally.
- `GET /v1/agents/:id/edits/pending` returns the approved edits that wait for this agent. See Section 6.4.
- `POST /v1/agents/:id/edits/results` takes the results of these edits.

An older service, for example a site that is not updated yet, gives a later snapshot the current sequence. `alf` works with both: it stores the sequence that the answer to the upload names.

Two consequences worth noting:

- **The first snapshot is at sequence 0.** Because `agents.latest_sequence` initialises to 0 and the first snapshot keeps that value. So `last_synced_sequence == 0` does **not** mean "fresh agent" — it means "first snapshot has been uploaded." That ambiguity is exactly why `last_synced_sequence` is an `Option<u64>` in the state file rather than a bare `u64`. `None` is "never synced"; `Some(0)` is "synced once."
- **Re-uploading a snapshot advances the snapshot floor.** If the CLI uploads a fresh snapshot when the cloud already has deltas, `latest_snapshot_seq` jumps forward and the older deltas become invisible to the *default* `restore` (the server filters `sequence > latest_snapshot_seq`). Prior snapshots and deltas are **retained** in the DB, so point-in-time restore (`--at-sequence N`) still works. A fresh snapshot is therefore a non-destructive **rollover**, not a history wipe — provided it contains the full current state. `alf sync` only does this deliberately (never to upload an empty/stale workspace); see §6.1.

### 6.1 Re-snapshot on tracked-file change (WP3)

Arbitrary files the agent opts into syncing via `alf add` (tracked in `<workspace>/.alf-include.json`, stored under `raw/openclaw/`) are **opaque bytes** — the delta format carries only memory records and credentials, not arbitrary files. So when a tracked file is added, modified, or removed, `alf sync` cannot express that as a delta.

Instead, in the delta path, `alf sync` compares the tracked files (and the include list / `.alf-sync-log.md`) in the freshly-exported archive against the local base snapshot. If anything tracked changed, it **uploads a full snapshot** (a rollover with a new sequence) rather than pushing a delta. The new snapshot is the complete current state, so superseding the intervening deltas for the default restore is correct and lossless. A memory-only sync still pushes an efficient delta.

Deletions are handled before export: if a tracked file no longer exists on disk, `alf sync` removes it from `.alf-include.json` and appends a note to `.alf-sync-log.md` (so the agent can later answer "what happened to notes.txt"). That removal is itself a tracked change, so it re-snapshots; on restore the file is simply absent.

### 6.2 Memory record identity, chunking, and delta granularity (WP2, WP4.1)

What becomes a *memory record* — and therefore what a delta can carry — is decided per file by the OpenClaw adapter's source-handler table (`SOURCE_HANDLERS` in [`adapter-openclaw/src/memory_parser.rs`](../adapter-openclaw/src/memory_parser.rs), first match wins). Each location maps to a `memory_type`, a `namespace`, and a chunking strategy: `OneRecordPerFile` (procedures, `memory/curated/`, active-context, and any other `memory/*.md`) or a fence-aware `SplitByHeading` (daily journals, `MEMORY.md`). `SplitByHeading` ignores `## ` lines inside ` ``` ` code fences and drops empty-bodied sections — including a leading `# date` header — so a daily file yields one record per real entry, not a spurious date-header fragment. Full mapping: [adapter-openclaw/README.md](../adapter-openclaw/README.md#mapping-openclaw-memory-to-alf).

Record IDs are **content-addressed birth ids** (WP4.1) — `UUID v5(ns, "content-v1:{agent_id}:{origin_file}:{sha256(content)}:{occurrence}")`, with the hash covering trailing-whitespace-trimmed content and `occurrence` disambiguating byte-identical duplicates within one file. A birth id names a record only at first sight; from then on identity is **carried forward by reconciliation** (§6.3). Both markdown adapters (OpenClaw and ZeroClaw's markdown backend) share the scheme; ZeroClaw's brain.db and Hermes sessions keep their native stable ids.

Two historical notes retained for archive archaeology: **0.1.8** re-chunked existing daily / `MEMORY.md` files (dropped `# date` header records, renumbered survivors — one larger-than-usual delta, absorbed by the indexer's truncate-and-reload). Before **WP4.1**, ids were *positional* (`path:section_index`): an insert/remove/re-rank renumbered every later section, reassigning ids to different sections' content. Existing agents' positional ids are never re-minted — reconciliation matches their unchanged content and carries the old ids forever, so the WP4.1 upgrade produces **no** migration delta.

### 6.3 Base-aware reconciliation (WP4.1)

OpenClaw's real agent *curates* `MEMORY.md` in place — overwrites sections, re-ranks them, drops what stopped mattering — so re-extraction alone cannot tell "the same memory, edited" from "one memory deleted, another created". `alf sync` therefore runs `alf_core::reconcile` between export and diff: the fresh records are matched against the local base snapshot in five deterministic passes (exact id+content, exact content per file, markdown heading per file, id fallback, leftovers), and matched records **carry the base record's `id` and `created_at`/`observed_at` forward**. Unchanged records are carried verbatim, so volatile re-stamps (file-mtime `updated_at`, shifted line numbers) never surface as spurious updates. The pass table and guarantees live in [`alf-core/src/reconcile.rs`](../alf-core/src/reconcile.rs) and the design doc ([wp4.1-robust-diff-delta-design.md](multi-agent-support/wp4.1-robust-diff-delta-design.md) §5).

What each workspace event now costs (asserted by lifecycle stage **Z14**):

| Event on a curated file | Memory delta | Raw delta |
| --- | --- | --- |
| Touch / re-save identical bytes | nothing (`no_changes`) | — |
| Reorder / re-rank sections | nothing | 1 file |
| Edit one section's body (heading stable) | exactly 1 update — same id, original `created_at` | 1 file |
| Add / remove a section | exactly 1 create / delete | 1 file |
| Rename a heading and edit its body | 1 delete + 1 create (lineage break, accepted) | 1 file |
| Move a section to another file | 1 delete + 1 create (matching is per-file by design) | 2 files |

The reconciled records are written back into the export archive **before** anything is uploaded or persisted — one buffer feeds the delta diff, the tracked-file re-snapshot upload, and the local base (`replace_memory_records` in [`alf-core/src/rebuild.rs`](../alf-core/src/rebuild.rs)). That single-buffer rule is load-bearing: if the uploaded snapshot and the persisted base ever diverged, local and cloud record ids would part ways permanently. Consequences worth knowing: `created_at` is frozen at a record's first observation (stable partition assignment; updates may rewrite nominally "sealed" partitions — sealing is advisory, spec RFC pending); reconciliation runs only in `sync` (plain `alf export` is identity-naive and mints birth ids); an overwritten memory is gone from the *live* store because the agent chose to overwrite it, and stays recoverable via `alf restore --at-sequence N` (§10).

A delete entry of a delta holds the ID of the record and not its text: `content` is `(deleted)`. The older snapshots and deltas in the cloud still hold the text.

### 6.4 Approved edits

An **approved edit** changes one memory, one text of the identity, or the user profile of an agent. A person makes it in the web app, or a program makes it with an API key that has this right. The service keeps the edit until the host of the agent asks for it. The service itself changes no memory: `alf` writes the edit into the workspace, and the same sync carries the change to the cloud.

The workspace stays the source of truth. Before each write, `alf` compares the target with the text that the author of the edit saw. When the agent changed the target since then, `alf` writes nothing, and a person decides.

**Steps.** `alf sync` does all steps under the lock of the agent:

1. With `--recover`: rebuild the local base from the cloud (Section 9).
2. Send the results that an earlier sync could not send.
3. Ask the service for the approved edits.
4. Write the edits into the workspace. Then write each outcome into the edits file.
5. Export the workspace.
6. Match the exported records with the base (Section 6.3). A record that an edit changed keeps its `id` and its `created_at`, also when its heading changed.
7. Check that the export shows each edit. An edit that it does not show gets the result `failed`.
8. Push a delta or a snapshot. With no change, push nothing.
9. Write into the edits file which sync carried the edits. Then write the new base and the state file.
10. Send the results. Remove each result that the service took from the edits file.

A first sync does not ask for edits. `alf sync --all` does these steps for each agent.

**Results.**

| Result | Meaning | What happens next |
| --- | --- | --- |
| `applied` | The workspace holds the edit, and a sync carried it. | Nothing. |
| `needs_review` | The target changed after the edit was made. `alf` wrote nothing. | A person decides in the web app. |
| `failed` | `alf` cannot write the edit, or the export does not show it. The reason says why. | A person can make a new edit. |
| `deferred` | The store was busy, or a file changed at that moment. `alf` wrote nothing. | The edit stays approved, and the next sync tries again. The service gets no result. |

Which targets `alf` can change depends on the runtime. See [What each runtime can take](cli-reference.md#what-each-runtime-can-take).

**Errors.** An approved edit never makes a sync fail. When a request fails, `alf` prints a message on stderr and syncs without the edits. They stay approved. `alf` waits at most 30 seconds for each request about edits. A service that does not know these requests is no error: `alf` syncs as before and prints nothing.

One answer of the service has a size limit. When more edits wait, the output has `"more": true`, and the next sync gets the next part.

**The edits file.** `~/.alf/state/{agent_id}.edits.json` has the mode 0600 and holds no text of an edit:

```json
{
  "last_checked_at": "2026-12-24T01:26:21.454365830Z",
  "results": [
    {
      "edit_id": "0193f1c2-5d0e-7a40-9c1e-2f6b8d3a1e01",
      "layer": "memory",
      "operation": "update",
      "status": "applied",
      "target_key": "15649895-9940-5036-8530-ecf254e41f90",
      "written_hash": "sha256:9846fc3a2338c2982534b6ad4a26955409e4a2ae5555fabb9b15fd62f1b4fbfd",
      "settled": true,
      "sync": {
        "kind": "delta",
        "sequence": 2,
        "id": "00000000-0000-4000-8000-000000000002"
      }
    }
  ]
}
```

`last_checked_at` is the time of the last answer about edits. `settled` is `false` from the write until a push carries the edit. `results` is empty when the service has all results. When the file is damaged, `alf` starts with an empty one: the edits are still approved, and `alf` finds in the workspace which of them are written.

**After a stop.** `alf` can stop at any point, for example when the host shuts down. No edit is lost, and no edit is written twice:

| `alf` stopped | What is left | The next `alf sync` |
| --- | --- | --- |
| After it got the edits, before it wrote one | Nothing | Gets the same edits again. |
| After it wrote an edit, before the edits file had the outcome | The workspace holds the new text. | Gets the edit again, finds its text in the workspace, and writes nothing. |
| After the edits file had the outcomes, before the push | The workspace holds the change, and the edits file holds the outcomes. | Pushes the change and sends the results. |
| After the push, before the edits file named the sync | The cloud holds the change. The base is old. | After a delta: fails with a sequence conflict. Run `alf sync --recover`. The result is `applied`, but it does not name the sync. |
| After the edits file named the sync, before the new base was written | The same, and the edits file names the sync. | After a delta: fails with a sequence conflict. Run `alf sync --recover`. The result names the sync. |
| After the new base was written, before the results were sent | The edits file holds the results. | Sends the results first. |
| After the service took the results, before the edits file was cleared | The service and the edits file hold the results. | Sends the results again. The service ignores the second copy. |

After the push of a snapshot, there is no conflict: the next `alf sync` uploads a snapshot again. The watch loop of `alf mcp serve` does the `--recover` sync itself.

**Head restore.** `alf restore` also gets the approved edits and writes them into the restored workspace, under the same lock. It pushes nothing and sends no results. `warnings` in its output says how many edits the workspace now holds. The next `alf sync` carries them and sends the results. Before the restore replaces the workspace, `alf` forgets each outcome that no sync carried, because the restore can undo the write. A host can have no mapping of the agent, while the restored install has several agents. Then the restore writes no edits, and the next `alf sync` gets them. A point-in-time preview and a dry run ask for no edits.

**The watch loop.** A person can approve an edit while no file changes. So the watch loop of `alf mcp serve` asks for approved edits once in each default sync interval. The interval starts at the last sync or request. When edits wait, it runs one sync. The files that this sync wrote start no second sync. A later write of the agent to the same file does start one. See [Section 4.7 of the MCP manual](alf-mcp-server-user-manual.md#47-approved-edits).

## 7. State transitions in `sync.rs`

```mermaid
flowchart TD
    A[alf sync] --> B{"last_synced_sequence is None?"}
    B -- yes --> FS["First sync: register + upload full snapshot at seq 0"]
    B -- no --> H{base.alf exists?}
    H -- yes --> E["Approved edits: send old results, get the edits, write them into the workspace"]
    E --> X["Export the workspace"]
    X --> D["Delta path: compute + push delta at seq N+1, then send the results"]
    H -- no --> R{--recover passed?}
    R -- no --> ERR["Bail: 'Local delta base missing.\nRun: alf sync --recover'"]
    R -- yes --> P[Pull cloud snapshot + deltas, write base.alf under ~/.alf/state/]
    P --> E
```

The decision is sequential. Read `last_synced_sequence` first; that alone decides whether this is a first sync. If not, check `base.alf` on disk to choose between the delta path and the recovery path.

A short branch table:

| `last_synced_sequence` | base.alf | Branch |
| --- | --- | --- |
| `None` | (any) | First sync. If base.alf happens to exist, it gets overwritten. |
| `Some(N)` | present | Approved edits, then delta sync at `base_sequence: N`. |
| `Some(N)` | absent | Bail with `alf sync --recover` message; or, with `--recover`, pull cloud → write base.alf → approved edits → delta. |

> **`Some(0)` is normal.** It is the post-first-sync state, not a fresh state. The `Option` wrapper carries the disambiguation that older code tried (and failed) to encode in `last_synced_at`.

### Atomic-write invariant

Both `restore` and `sync` write `base.alf` **before** the state file. This means `state.toml` exists ⇒ `base.alf` was written successfully at the moment of the last write. After a push, `sync` writes the edits file before both: it then says which sync carried the approved edits, also after a stop between these writes. Violations of the invariant can only come from:

- (a) running an old CLI that did not persist `base.alf` (the pre-`5511a15` `alf restore` was the dominant such bug);
- (b) external deletion of `base.alf` after the fact;
- (c) the two files living on filesystems with different durability guarantees.

All three present to `sync` as "state.toml present + base.alf absent" and route to the same recovery path.

## 8. Ephemeral-runtime cases (the primary failure surface)

Ephemeral runtimes (Fly machines without `persist_rootfs`, the most common production deployment) are the dominant caller of `alf sync`. They invoke it from three places, none of which can pass interactive flags:

- The Fly suspend exec (returns `409 alf_sync_failed` to the caller on non-zero exit).
- The shutdown handler trap (runs `alf sync` on SIGTERM).
- Boot-time `alf restore` (non-fatal on failure).

Below, every reachable combination of disk state at the time `alf sync` runs.

### E1 — Cold start, cloud has nothing for this agent

- Boot: `alf restore` returns "no snapshot available," exits non-zero, `50-configure-runtime` logs a warning and continues.
- Disk after boot: state.toml absent, base.alf absent. `last_synced_sequence: None`.
- First `alf sync` (suspend or shutdown): **first-sync branch** — registers the agent, uploads the workspace as a snapshot at sequence 0, writes both files. Saved state: `last_synced_sequence: Some(0)`.
- Outcome: correct.

### E2 — Cold start, cloud has prior data

- Boot: `alf restore` succeeds, populates the workspace, writes `base.alf` and state.toml atomically.
- Disk after boot: state.toml present (with `last_synced_sequence: Some(N)`), base.alf present.
- `alf sync`: **delta branch** — picks up any changes the agent has made since boot.
- Outcome: correct. **This is the expected production happy path.**

### E3 — Cold start, restore skipped (no `AGENT_ID` env)

- Boot: `50-configure-runtime` logs `phase=alf_restore_skip reason=no_AGENT_ID`. Workspace stays empty.
- Disk after boot: state.toml absent, base.alf absent. `last_synced_sequence: None`.
- `alf sync`: would take the **first-sync branch** if invoked. **This is dangerous if there is existing cloud data for this agent.** Guard: when `register_agent` returns 409 (agent already exists), `alf sync` warns and requires `--force-first-sync` to proceed. Default is to bail.
- Outcome after guard: correct (bails cleanly; an operator must intervene with either `alf restore` first or `--force-first-sync`).

**A different agent with the same ID.** The ID of a new agent comes from its workspace path, so two hosts with the same path start with the same ID.

- **Another account has the ID.** `alf sync` gives the agent a random ID and syncs. The ID changes in `.alf-agent-id` and in the `[[agents]]` row, and the vault and its key move with it. This happens only on a first sync.
- **Your account has the ID**, for example from another host. `alf` cannot tell a new agent from a host that lost its files, so the guard above applies. To give the new agent an ID of its own, before you add credentials to its vault:
  1. Write a new UUID to `<workspace>/.alf-agent-id`.
  2. Remove the `[[agents]]` row of the agent from `~/.alf/config.toml`.
  3. Run `alf check -r <runtime> -w <workspace>`, then `alf sync`.

  Two agents of one account also need different names.

### E4 — Pre-`5511a15` restore on this rootfs (the failing log)

This is the case behind the production failure that motivated this work.

- Boot: an older CLI's `alf restore` populated the workspace and wrote state.toml (`last_synced_sequence: Some(0)`), but did **not** write `base.alf`.
- Disk after boot: state.toml present, base.alf absent.
- `alf sync` before this work: crashed with `Failed to read previous snapshot at /config/.alf/state/{id}-snapshot.alf: No such file or directory`.
- `alf sync` now: sees `last_synced_sequence: Some(0)` (not a first sync), checks `local_base_exists` (false), bails with a clear actionable error pointing to `alf sync --recover`. The Fly suspend handler surfaces this as 409 with the message in the body.
- Migration path: an operator runs `alf sync --recover` once via Fly exec. Recovery pulls the cloud snapshot and deltas, materialises `base.alf` under `~/.alf/state/`, then proceeds as a normal delta sync. Subsequent syncs take E2.
- Outcome: deterministic, no data loss, requires one explicit recovery operation per affected runtime.

### E5 — Suspend → start cycle (no rootfs reset)

- State preserved in place. Disk: state.toml + base.alf both present.
- `alf sync`: delta branch. Same as E2.

### E6 — Stop → start cycle, ephemeral rootfs

- Rootfs wiped. Boot runs `alf restore` again. Reduces to E1 or E2 depending on whether the agent has any cloud data yet.

### E7 — 409 on `push_delta`

- Cloud has advanced past our `last_synced_sequence` (e.g. a parallel runtime synced for the same agent).
- `push_delta` returns 409 with the cloud's latest sequence in a header.
- The CLI surfaces this; the operator should `alf restore` before retrying.
- The same error comes after `alf sync` stopped between its push and the write of the new base. No other host is involved then. Run `alf sync --recover`: the workspace already holds the newest state (see the table in [Section 6.4](#64-approved-edits)).

### E8 — Multiple agents in `~/.alf/state/`

- More than one `*.toml` under the state directory.
- Commands that need an agent ID (`restore`, `purge`) require `-a <agent-id>` to disambiguate. `resolve_agent_id` enforces this.

### E9 — Vault never reached the cloud (pre-0.1.8 snapshot-timing + poisoned local base)

The symptom: the agent has a populated local vault (`~/.alf/vault/credentials.json`, N records) but the cloud shows **0 credentials** ("Metadata only"). `alf check` is green (`ready_to_sync: true`) because it only inspects the *local* vault file — it never compares against cloud Layer 4. The web dashboard shows the giveaway: a snapshot + several deltas, but Credentials = 0 items.

How an agent gets here — two facts compound:

1. **Pre-0.1.8 deltas dropped Layer 4 entirely.** Credentials reached the cloud only in a full snapshot (first sync). A credential added with `alf vault add` *after* sequence 0 was silently never uploaded by any delta. (This is the gap fixed in 0.1.8 — `CHANGELOG` "Credential vault now syncs incrementally".)
2. **The local base snapshot is poisoned.** `persist_local` copies the *full freshly-exported archive* — which always includes the live vault — over `base.alf` on **every** sync, including deltas. So the local base contains the vault even though the cloud never received it.

The result is that **upgrading to 0.1.8 does not self-heal.** 0.1.8's credential delta is gated by `diff_credentials(prev_creds, curr_creds)`, where `prev_creds` is read from the *local base*. Since the poisoned local base already carries the vault and the current export carries the same vault, the by-id diff is empty → no credentials attach → the vault is never back-filled. The fix's change-detector is comparing against a local base that disagrees with the cloud.

- This is the case behind the production observation: an agent on the Docker runtime whose vault never reached the cloud while a mac agent's did, purely because of snapshot timing.
- Affects any agent that added vault credentials *after* its first sync on a CLI ≤ 0.1.6 and later upgraded.
- Migration path (0.1.9+): run **`alf sync --recover`** once. It re-pulls the cloud-reconstructed base — overwriting the poisoned local base — and re-derives the delta against cloud truth, so the live vault surfaces as `creates`. No need to delete the base file first; `--recover` is now effective with a base present (see §9). On a pre-0.1.9 CLI, `--recover` no-ops when a base exists, so you must `rm` the local base first — see the §11 runbook.
- Self-detect: `alf check` reports `vault.parity_ok: false` (and a `vault_not_synced` warning) when the local vault count exceeds the cloud's, so an agent can trigger the recovery itself.
- Outcome: one recovery operation per affected agent; no data loss (the recovery uploads a fresh credential-bearing delta at the next sequence).

## 9. What `--recover` does (and does not)

`alf sync --recover` does one thing beyond a normal sync: it calls the cloud's `restore` endpoint, merges the snapshot and any deltas, and writes the result to `~/.alf/state/{agent_id}-snapshot.alf`, then takes the normal delta path against that freshly-pulled base. The recovery does **not** touch the workspace.

The recovery comes first, before the approved edits and before the export. An approved edit names a record by its ID in the base, so `alf` needs the base to find the record. The normal steps of a sync follow, and one of them writes the approved edits into the workspace (Section 6.4).

If you need to repopulate the workspace itself from the cloud (e.g. you have a fresh container with an empty `/config/.openclaw/workspace`), use `alf restore`, not `alf sync --recover`.

**`--recover` is effective whether or not a local base already exists** (changed in 0.1.9). When a base is present it is **overwritten** with the cloud-reconstructed base before the delta is computed — so a stale or diverged ("poisoned") local base is repaired against cloud truth. This is the unattended self-heal for case E9: no operator needs to delete the base file first. It is non-destructive: the recovery changes no file of the workspace, and it replaces the base only after a successful cloud fetch.

The recovery emits a distinct human-readable progress line and includes `"recovered": true` in the JSON output, so suspend logs can distinguish a recovered sync from a regular delta sync.

## 10. Point-in-time restore (preview mode)

`alf restore --at-sequence N` reconstructs the agent's files as they looked after sequence `N` was applied — into a preview directory, touching neither the live workspace nor `~/.alf/state/`. The cloud invariants that make this safe:

- **Append-only history**: every delta is written to S3 once with sequence `K` and never rewritten. `deltas.compacted_into` exists in the schema for future compaction, but is not exercised today.
- **Snapshot rows are preserved**: the `snapshots` table retains every row ever inserted. The service picks the largest snapshot with `sequence <= N` and applies non-compacted deltas in `(snap.sequence, N]`.

### Preview contract

PIT is a deliberate read-only branch:

- `~/.alf/state/{id}.toml` and `~/.alf/state/{id}-snapshot.alf` are **not modified**.
- `last_synced_sequence` continues to point at head, so a subsequent `alf sync` is unaffected and will run against the head base — exactly as if the preview never happened.
- The live workspace is **not touched either** (since v1.1.0): the merged archive at sequence `N` is materialized into `~/.alf/preview/{agent_id}/seq-N/` (the three newest previews are kept; the JSON result carries `preview_path`). Before v1.1.0 the workspace itself was overwritten — runbooks written against that behavior must read the preview directory instead.

- A preview asks for no approved edits and writes none.

### Why preview-only

`alf sync`'s contract is "the workspace is the truth". If a PIT restore stamped `last_synced_sequence = Some(N)` for `N < head`, the next sync would compute a "rewind history to N" delta against an empty or partial workspace, which is exactly the silent-data-loss class we hardened against in §8. Preview mode side-steps that by never advancing the sync cursor backwards.

### Recovering from an accidental destructive sync

PIT also serves as the audit trail for sync mishaps: if `alf sync` is ever pointed at the wrong workspace and propagates unintended deletes, every prior delta still exists in S3 and Neon indexed by sequence. Recovery is `alf restore --at-sequence <last-good-N>` to inspect (the materialized tree lands in the preview directory), then plain `alf restore` (head) to rewrite the live workspace with the merged state and resume normal sync.

### Failure modes

- `--at-sequence N` where `N > agents.latest_sequence` → service returns 400 (`up_to_sequence N exceeds agent's latest sequence M`).
- Agent has never been synced → service returns 404 (same as a head restore).
- Negative `N` → CLI parse error (clap rejects).

## 11. Operator runbook

### Symptom: suspend fails with `alf_sync_failed: ... Failed to read previous snapshot ...`

This is **E4**. The local base file is missing while the state file claims a previous sync.

1. Connect to the runtime: `fly ssh console -a <app>` (or `fly machine exec`).
2. Run: `HOME=/config alf sync --recover -r openclaw -w /config/.openclaw/workspace`.
3. Verify: `ls -l /config/.alf/state/` should now show both `{agent_id}.toml` and `{agent_id}-snapshot.alf`.
4. Re-trigger suspend; it should succeed.

If this happens repeatedly on freshly spawned runtimes, the runtime image is still on a CLI version that does not write the snapshot during `alf restore`. Re-bake from a current image.

### Symptom: `alf sync` says "Agent already exists in cloud (HTTP 409). Refusing to upload as first sync."

This is the **E3 guard**. Either the agent ID was reused under a different identity, or `alf restore` was skipped at boot. Decide:

- The local workspace is the truth (you really do want to overwrite the cloud): `alf sync --force-first-sync ...`.
- The cloud is the truth: `alf restore` first, then `alf sync` normally.
- It is a different agent: give it an ID of its own (steps in case E3).

### Symptom: `alf sync` returns 409 from `push_delta`

This is **E7**. Another writer advanced the agent's sequence in the cloud.

1. `alf restore -r <runtime> -w <workspace>`.
2. `alf sync -r <runtime> -w <workspace>`.

If the last `alf sync` on this host stopped during its upload, and no other host syncs this agent, run `alf sync --recover -r <runtime> -w <workspace>` instead. It keeps the workspace as it is, apart from approved edits.

### Symptom: an approved edit does not arrive

1. Run `alf sync` and read `edits` in its output. Each item in `items` has a `status`, and a `reason` when the edit is not applied.
2. With no `edits` in the output, the service gave no answer about edits. If stderr has no error about edits, the service is older and does not offer them. The first sync of an agent has no `edits` either.
3. With `"fetched": 0`, no approved edit waits. Look at the edit in the web app: it can still wait for an approval.
4. With `deferred`, a store was busy, or a file changed at that moment. Run `alf sync` again.
5. Run `alf help status`. `edits.last_checked_at` says when the service last answered. `edits.unreported_results` counts the results that the service does not have yet.

### Symptom: local vault has credentials but the cloud shows 0 credentials

This is **E9**. The vault was added after first sync on a pre-0.1.8 CLI, so it was never uploaded; the local base is poisoned (it contains the vault the cloud lacks), so a plain `alf sync` detects no credential change.

`alf check` flags this directly: `vault.parity_ok: false` plus a `vault_not_synced` warning whose suggestion is the fix.

**On 0.1.9+ — one command, no file deletion:**

1. Connect to the runtime (`fly ssh console -a <app>` or `fly machine exec`).
2. `alf sync --recover -r openclaw -w /config/.openclaw/workspace`. `--recover` re-pulls the cloud-reconstructed base (overwriting the poisoned local base), then diffs the live vault against cloud truth — every credential surfaces as a `create` and is uploaded as a new delta. Non-destructive: the recovery changes no file of the workspace.
3. Verify: `alf check` now shows `vault.parity_ok: true`, and the dashboard's Credentials tab shows N items.

An agent running inside the runtime can execute this itself (steps 2–3); the recovery changes only the local base under `~/.alf`.

**On a pre-0.1.9 CLI**, `--recover` no-ops when a base is present, so first delete the poisoned base, then recover: resolve the home base (`$ALF_HOME` if set — the Docker runtime usually sets it to `/config` — else `$HOME`), `rm <base>/.alf/state/<agent-id>-snapshot.alf` (leave `<agent-id>.toml`), then run the `--recover` command above.

### Symptom: nothing wrong, just want to inspect state

`alf help status --human` lists the tracked agents, their `last_synced_sequence`, `last_synced_at`, whether the local base is present, and the number of edit results that wait for the next sync.
