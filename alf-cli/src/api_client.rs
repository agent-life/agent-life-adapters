//! Typed HTTP client for the agent-life sync service API.
//!
//! All methods use `reqwest::blocking` — the CLI is synchronous.
//! Size-aware upload: ≤4 MB uses the direct path, >4 MB uses presigned URLs.

use anyhow::{bail, Context, Result};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

use crate::config::Config;
use crate::schema::EditStatus;

// ---------------------------------------------------------------------------
// Size threshold for direct vs presigned upload
// ---------------------------------------------------------------------------

// API Gateway refuses a binary body above about 4.7 MB with 413, because it
// sends the body to Lambda as base64. 4 MB keeps a margin below that.
const DIRECT_UPLOAD_LIMIT: usize = 4_000_000; // 4 MB

/// True when a body of `len` bytes goes on the direct path (snapshots and deltas).
fn uses_direct_upload(len: usize) -> bool {
    len <= DIRECT_UPLOAD_LIMIT
}

/// The time limit of a request about edits. Shorter than the limit of the client:
/// a sync does not need these requests, so it must not wait long for them.
const EDITS_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Response types — aligned with the service API contract
// ---------------------------------------------------------------------------

/// Agent metadata returned by POST /v1/agents and GET /v1/agents/:id.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct AgentInfo {
    pub id: Uuid,
    pub name: String,
    pub source_runtime: Option<String>,
    pub created_at: String,
    pub latest_sequence: u64,
    /// Per-layer counts the service derives from the latest snapshot **folded
    /// with subsequent deltas** (delta-aware as of the service's read-path fix).
    /// Absent on the `POST /v1/agents` create response; present on
    /// `GET /v1/agents/:id`. Used by `alf check` for vault parity.
    #[serde(default)]
    pub layer_counts: Option<LayerCounts>,
}

/// Subset of the service's per-layer counts the CLI consumes. Only the fields
/// `alf check` needs; unknown fields are ignored by serde.
#[allow(dead_code)]
#[derive(Debug, Deserialize, Default)]
pub struct LayerCounts {
    #[serde(default)]
    pub credentials: u64,
    #[serde(default)]
    pub principals: u64,
    #[serde(default)]
    pub identity: u64,
}

/// Outcome of [`ApiClient::register_agent`].
///
/// `already_existed` is true when the server returned 409 (the agent was
/// already registered). The E3 guard in `alf sync` uses this to refuse to
/// upload an empty workspace as a fresh snapshot over an existing cloud
/// agent unless `--force-first-sync` is passed.
#[derive(Debug)]
pub struct RegisterAgentOutcome {
    pub info: AgentInfo,
    pub already_existed: bool,
}

/// The service holds this agent ID for another account. IDs are unique over all
/// accounts, and the ID of a new agent comes from its workspace path, so two
/// hosts with the same path start with the same ID.
#[derive(Debug)]
pub struct AgentIdInUse(pub Uuid);

impl std::fmt::Display for AgentIdInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "The agent ID {} belongs to another account", self.0)
    }
}

impl std::error::Error for AgentIdInUse {}

/// Returned by GET /v1/agents.
#[derive(Debug, Deserialize)]
struct AgentListResponse {
    agents: Vec<AgentInfo>,
}

/// Returned by PUT /v1/agents/:id/snapshot (direct upload).
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct SnapshotUploadResponse {
    pub snapshot_id: Uuid,
    pub sequence: u64,
    pub size_bytes: i64,
}

/// Returned by POST /v1/agents/:id/snapshot/upload (presigned initiation).
#[derive(Debug, Deserialize)]
struct UploadInitiateResponse {
    upload_url: String,
    snapshot_id: Uuid,
}

/// Returned by POST /v1/agents/:id/deltas (direct push).
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct DeltaUploadResponse {
    pub delta_id: Uuid,
    pub sequence: u64,
    pub size_bytes: i64,
}

/// Returned by POST /v1/agents/:id/deltas/upload (presigned initiation).
#[derive(Debug, Deserialize)]
struct DeltaInitiateResponse {
    upload_url: String,
    delta_id: Uuid,
}

/// Returned by GET /v1/agents/:id/restore.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct RestoreResponse {
    pub snapshot: Option<RestoreSnapshot>,
    pub deltas: Vec<RestoreDelta>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct RestoreSnapshot {
    pub url: String,
    pub snapshot_id: Uuid,
    pub sequence: u64,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct RestoreDelta {
    pub url: String,
    pub sequence: u64,
    pub size_bytes: i64,
    pub created_at: String,
}

/// Returned by GET /v1/agents/:id/deltas?since=N.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct PullDeltasResponse {
    pub deltas: Vec<PullDelta>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct PullDelta {
    pub sequence: u64,
    pub url: String,
    pub size_bytes: i64,
    pub created_at: String,
}

/// Returned by GET /v1/agents/:id/snapshot.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct SnapshotDownloadResponse {
    pub snapshot_url: String,
    pub snapshot_id: Uuid,
    pub sequence: u64,
}

/// Returned by DELETE /v1/agents/:id.
#[derive(Debug, Deserialize)]
pub struct DeleteAgentResponse {
    pub deleted: bool,
    pub objects_removed: u32,
}

/// Returned by GET /v1/agents/:id/edits/pending: the approved edits that wait
/// for this host.
#[derive(Debug, Deserialize)]
pub struct PendingEdits {
    /// Each one is an [`alf_core::Edit`]. The caller parses them one by one, so
    /// an edit with an unknown value does not hold back the others.
    #[serde(default)]
    pub edits: Vec<serde_json::Value>,
    /// The answer has a size limit, and more edits wait.
    #[serde(default)]
    pub more: bool,
}

/// The result of one edit, for POST /v1/agents/:id/edits/results.
#[derive(Debug, Serialize)]
pub struct EditReport<'a> {
    pub edit_id: Uuid,
    pub status: EditStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_key: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written_hash: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<&'a SyncRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_hash: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'a str>,
}

/// The sync that carried an edit to the service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRef {
    /// `delta` or `snapshot`.
    pub kind: String,
    pub sequence: u64,
    pub id: Uuid,
}

/// Returned by POST /v1/agents/:id/edits/results.
#[derive(Debug, Deserialize)]
pub struct EditResultsResponse {
    #[serde(default)]
    pub recorded: Vec<Uuid>,
    #[serde(default)]
    pub ignored: Vec<IgnoredResult>,
}

#[derive(Debug, Deserialize)]
pub struct IgnoredResult {
    pub edit_id: Uuid,
    #[serde(default)]
    pub reason: String,
}

/// Structured error from the service (e.g. 409 conflict body).
#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    error: String,
    detail: Option<String>,
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Client for the agent-life sync service.
///
/// Constructed from a [`Config`] which provides the API URL and key.
#[derive(Debug)]
pub struct ApiClient {
    api_url: String,
    api_key: String,
    http: Client,
}

impl ApiClient {
    /// Create a new client from config.
    ///
    /// Returns an error if the API key is not configured.
    pub fn from_config(config: &Config) -> Result<Self> {
        Self::from_config_with_timeout(config, std::time::Duration::from_secs(120))
    }

    /// Build a client with an explicit request timeout. `alf_status` uses a
    /// short timeout for its reachability probes (manual §3.1) so a blackholed
    /// backend can't stall the tool for the default two minutes per agent.
    pub fn from_config_with_timeout(config: &Config, timeout: std::time::Duration) -> Result<Self> {
        if config.service.api_key.is_empty() {
            bail!(
                "No API key configured. Run `alf login` to authenticate, \
                 or set the key in ~/.alf/config.toml"
            );
        }
        // `[service] ca_file` adds roots to the built-in ones. The same client
        // makes the presigned uploads and downloads, so they trust them too.
        let mut builder = Client::builder().timeout(timeout);
        if let Some(ca_file) = &config.service.ca_file {
            for cert in load_ca_file(Path::new(ca_file))? {
                builder = builder.add_root_certificate(cert);
            }
        }
        let http = builder
            .build()
            .with_context(|| match &config.service.ca_file {
                Some(ca_file) => format!("failed to build HTTP client with CA file {ca_file}"),
                None => "failed to build HTTP client".to_string(),
            })?;

        Ok(Self {
            api_url: config.service.api_url.trim_end_matches('/').to_string(),
            api_key: config.service.api_key.clone(),
            http,
        })
    }

    // ── Agent management ──────────────────────────────────────────

    /// Register a new agent with the service.
    ///
    /// Returns the agent info plus a flag indicating whether the agent already
    /// existed in the cloud (the server returned 409 instead of 201). Callers
    /// like `alf sync` use the flag to implement the E3 guard
    /// (refuse to upload an empty workspace as a "first sync" over an existing
    /// cloud agent unless `--force-first-sync` is passed).
    ///
    /// If the agent already exists (409), the existing record is fetched via
    /// GET so the caller still gets a populated `AgentInfo`.
    pub fn register_agent(
        &self,
        agent_id: Uuid,
        name: &str,
        source_runtime: &str,
    ) -> Result<RegisterAgentOutcome> {
        let body = serde_json::json!({
            "id": agent_id,
            "name": name,
            "source_runtime": source_runtime,
        });

        let resp = self
            .http
            .post(format!("{}/agents", self.api_url))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .context("failed to contact sync service")?;

        match resp.status() {
            StatusCode::CREATED => {
                let info = resp
                    .json::<AgentInfo>()
                    .context("failed to parse agent response")?;
                Ok(RegisterAgentOutcome {
                    info,
                    already_existed: false,
                })
            }
            StatusCode::CONFLICT => {
                // The service answers 409 in three cases: this account has the
                // id (the E3 guard's "already exists" path), another account has
                // the id, or this account has another agent with the name.
                match self.get_agent(agent_id) {
                    Ok(info) => Ok(RegisterAgentOutcome {
                        info,
                        already_existed: true,
                    }),
                    Err(err) if !format!("{err:#}").contains("HTTP 404") => {
                        Err(err.context("registration rejected (HTTP 409)"))
                    }
                    Err(_) if self.agent_name_in_use(name)? => bail!(
                        "registration rejected (HTTP 409): the agent NAME '{name}' is \
                         already in use by another agent in this account (names must be \
                         unique). Give this agent a different name and re-run `alf sync`."
                    ),
                    Err(_) => Err(AgentIdInUse(agent_id).into()),
                }
            }
            status => {
                let body = resp.text().unwrap_or_default();
                bail!("register agent failed (HTTP {}): {}", status, body)
            }
        }
    }

    /// Whether an agent of this account has the name.
    fn agent_name_in_use(&self, name: &str) -> Result<bool> {
        let resp = self.authed_get("/agents")?;
        check_status(&resp, StatusCode::OK, "list agents")?;
        let list = resp
            .json::<AgentListResponse>()
            .context("failed to parse agent list")?;
        Ok(list.agents.iter().any(|a| a.name == name))
    }

    /// Get agent metadata.
    pub fn get_agent(&self, agent_id: Uuid) -> Result<AgentInfo> {
        let resp = self.authed_get(&format!("/agents/{}", agent_id))?;
        check_status(&resp, StatusCode::OK, "get agent")?;
        resp.json::<AgentInfo>()
            .context("failed to parse agent response")
    }

    /// Delete an agent and all cloud sync blobs for it (`DELETE /v1/agents/:id`).
    pub fn delete_agent(&self, agent_id: Uuid) -> Result<DeleteAgentResponse> {
        let resp = self
            .http
            .delete(format!("{}/agents/{}", self.api_url, agent_id))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .send()
            .context("failed to delete agent")?;

        match resp.status() {
            StatusCode::OK => resp
                .json::<DeleteAgentResponse>()
                .context("failed to parse delete agent response"),
            StatusCode::NOT_FOUND => {
                bail!("delete agent: not found (HTTP 404)");
            }
            StatusCode::UNAUTHORIZED => {
                bail!(
                    "delete agent: authentication failed (HTTP 401). Check your API key in ~/.alf/config.toml"
                );
            }
            status => {
                let body = resp.text().unwrap_or_default();
                bail!("delete agent failed (HTTP {}): {}", status, body);
            }
        }
    }

    // ── Snapshot upload ───────────────────────────────────────────

    /// Upload a full snapshot. Uses direct PUT for ≤4 MB, presigned for larger.
    pub fn upload_snapshot(&self, agent_id: Uuid, data: &[u8]) -> Result<SnapshotUploadResponse> {
        if uses_direct_upload(data.len()) {
            self.upload_snapshot_direct(agent_id, data)
        } else {
            self.upload_snapshot_presigned(agent_id, data)
        }
    }

    fn upload_snapshot_direct(
        &self,
        agent_id: Uuid,
        data: &[u8],
    ) -> Result<SnapshotUploadResponse> {
        let resp = self
            .http
            .put(format!("{}/agents/{}/snapshot", self.api_url, agent_id))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(data.to_vec())
            .send()
            .context("failed to upload snapshot")?;

        check_status(&resp, StatusCode::CREATED, "upload snapshot")?;
        resp.json::<SnapshotUploadResponse>()
            .context("failed to parse snapshot upload response")
    }

    fn upload_snapshot_presigned(
        &self,
        agent_id: Uuid,
        data: &[u8],
    ) -> Result<SnapshotUploadResponse> {
        // 1. Initiate — get presigned URL
        let resp = self
            .http
            .post(format!(
                "{}/agents/{}/snapshot/upload",
                self.api_url, agent_id
            ))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .send()
            .context("failed to initiate snapshot upload")?;

        check_status(&resp, StatusCode::OK, "initiate snapshot upload")?;
        let initiate: UploadInitiateResponse = resp
            .json()
            .context("failed to parse upload initiate response")?;

        // 2. Upload directly to S3 via presigned URL
        let resp = self
            .http
            .put(&initiate.upload_url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(data.to_vec())
            .send()
            .context("failed to upload snapshot to S3")?;

        if !resp.status().is_success() {
            bail!("S3 upload failed (HTTP {})", resp.status());
        }

        // 3. Confirm
        let resp = self
            .http
            .post(format!(
                "{}/agents/{}/snapshot/upload/{}/confirm",
                self.api_url, agent_id, initiate.snapshot_id
            ))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .send()
            .context("failed to confirm snapshot upload")?;

        check_status(&resp, StatusCode::CREATED, "confirm snapshot upload")?;
        resp.json::<SnapshotUploadResponse>()
            .context("failed to parse snapshot confirm response")
    }

    // ── Snapshot download ─────────────────────────────────────────

    /// Download the latest snapshot for an agent.
    ///
    /// Returns the snapshot bytes.
    #[allow(dead_code)]
    pub fn download_snapshot(&self, agent_id: Uuid) -> Result<(Vec<u8>, u64)> {
        let resp = self.authed_get(&format!("/agents/{}/snapshot", agent_id))?;
        check_status(&resp, StatusCode::OK, "download snapshot")?;

        let info: SnapshotDownloadResponse = resp
            .json()
            .context("failed to parse snapshot download response")?;

        // Fetch actual bytes from the presigned URL
        let resp = self
            .http
            .get(&info.snapshot_url)
            .send()
            .context("failed to download snapshot from S3")?;

        if !resp.status().is_success() {
            bail!("S3 download failed (HTTP {})", resp.status());
        }

        let bytes = resp.bytes().context("failed to read snapshot bytes")?;
        Ok((bytes.to_vec(), info.sequence))
    }

    // ── Restore ───────────────────────────────────────────────────

    /// Get the restore payload: snapshot URL + delta URLs.
    ///
    /// When `up_to_sequence` is `Some(N)`, the service returns a point-in-time
    /// view: the largest snapshot with sequence ≤ N, plus all deltas with
    /// sequence in `(snapshot.sequence, N]`. When `None`, returns head.
    pub fn restore(&self, agent_id: Uuid, up_to_sequence: Option<u64>) -> Result<RestoreResponse> {
        let path = match up_to_sequence {
            Some(n) => format!("/agents/{}/restore?up_to_sequence={}", agent_id, n),
            None => format!("/agents/{}/restore", agent_id),
        };
        let resp = self.authed_get(&path)?;
        check_status(&resp, StatusCode::OK, "restore")?;
        resp.json::<RestoreResponse>()
            .context("failed to parse restore response")
    }

    /// Download bytes from a presigned URL (for snapshot or delta).
    pub fn download_presigned(&self, url: &str) -> Result<Vec<u8>> {
        let resp = self
            .http
            .get(url)
            .send()
            .context("failed to download from presigned URL")?;

        if !resp.status().is_success() {
            bail!("presigned download failed (HTTP {})", resp.status());
        }

        let bytes = resp.bytes().context("failed to read response bytes")?;
        Ok(bytes.to_vec())
    }

    // ── Delta push ────────────────────────────────────────────────

    /// Push a delta. Uses direct POST for ≤4 MB, presigned for larger.
    ///
    /// Returns `Err` with a descriptive message on 409 conflict — the caller
    /// should tell the user to pull first.
    pub fn push_delta(
        &self,
        agent_id: Uuid,
        base_sequence: u64,
        data: &[u8],
    ) -> Result<DeltaUploadResponse> {
        if uses_direct_upload(data.len()) {
            self.push_delta_direct(agent_id, base_sequence, data)
        } else {
            self.push_delta_presigned(agent_id, base_sequence, data)
        }
    }

    fn push_delta_direct(
        &self,
        agent_id: Uuid,
        base_sequence: u64,
        data: &[u8],
    ) -> Result<DeltaUploadResponse> {
        let resp = self
            .http
            .post(format!(
                "{}/agents/{}/deltas?base_sequence={}",
                self.api_url, agent_id, base_sequence
            ))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(data.to_vec())
            .send()
            .context("failed to push delta")?;

        if resp.status() == StatusCode::CONFLICT {
            let latest = resp
                .headers()
                .get("x-latest-sequence")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());

            match latest {
                Some(seq) => bail!(
                    "Sequence conflict: your local state is at sequence {} but the \
                     server is at {}. Pull the latest changes first:\n  \
                     alf restore -r <runtime> -w <workspace> --agent {}",
                    base_sequence,
                    seq,
                    agent_id
                ),
                None => bail!(
                    "Sequence conflict: your local state is out of date. \
                     Pull the latest changes first."
                ),
            }
        }

        check_status(&resp, StatusCode::CREATED, "push delta")?;
        resp.json::<DeltaUploadResponse>()
            .context("failed to parse delta upload response")
    }

    fn push_delta_presigned(
        &self,
        agent_id: Uuid,
        base_sequence: u64,
        data: &[u8],
    ) -> Result<DeltaUploadResponse> {
        // 1. Initiate
        let resp = self
            .http
            .post(format!(
                "{}/agents/{}/deltas/upload?base_sequence={}",
                self.api_url, agent_id, base_sequence
            ))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .send()
            .context("failed to initiate delta upload")?;

        if resp.status() == StatusCode::CONFLICT {
            let latest = resp
                .headers()
                .get("x-latest-sequence")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());

            match latest {
                Some(seq) => bail!(
                    "Sequence conflict: your local state is at sequence {} but the \
                     server is at {}. Pull the latest changes first.",
                    base_sequence,
                    seq
                ),
                None => bail!(
                    "Sequence conflict: your local state is out of date. \
                     Pull the latest changes first."
                ),
            }
        }

        check_status(&resp, StatusCode::OK, "initiate delta upload")?;
        let initiate: DeltaInitiateResponse = resp
            .json()
            .context("failed to parse delta initiate response")?;

        // 2. Upload to S3
        let resp = self
            .http
            .put(&initiate.upload_url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(data.to_vec())
            .send()
            .context("failed to upload delta to S3")?;

        if !resp.status().is_success() {
            bail!("S3 upload failed (HTTP {})", resp.status());
        }

        // 3. Confirm
        let resp = self
            .http
            .post(format!(
                "{}/agents/{}/deltas/upload/{}/confirm",
                self.api_url, agent_id, initiate.delta_id
            ))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .send()
            .context("failed to confirm delta upload")?;

        check_status(&resp, StatusCode::CREATED, "confirm delta upload")?;
        resp.json::<DeltaUploadResponse>()
            .context("failed to parse delta confirm response")
    }

    // ── Delta pull ────────────────────────────────────────────────

    /// List deltas since a given sequence number.
    #[allow(dead_code)]
    pub fn pull_deltas(&self, agent_id: Uuid, since: u64) -> Result<PullDeltasResponse> {
        let resp = self.authed_get(&format!("/agents/{}/deltas?since={}", agent_id, since))?;
        check_status(&resp, StatusCode::OK, "pull deltas")?;
        resp.json::<PullDeltasResponse>()
            .context("failed to parse pull deltas response")
    }

    // ── Approved edits ────────────────────────────────────────────

    /// Get the approved edits of an agent. `None`: this service has no curation.
    pub fn pending_edits(&self, agent_id: Uuid) -> Result<Option<PendingEdits>> {
        let request = self.http.get(format!(
            "{}/agents/{}/edits/pending",
            self.api_url, agent_id
        ));
        self.edits_request(request)
    }

    /// Send the results of edits. `None`: this service has no curation.
    pub fn send_edit_results(
        &self,
        agent_id: Uuid,
        results: &[EditReport<'_>],
    ) -> Result<Option<EditResultsResponse>> {
        let request = self
            .http
            .post(format!(
                "{}/agents/{}/edits/results",
                self.api_url, agent_id
            ))
            .json(&serde_json::json!({ "results": results }));
        self.edits_request(request)
    }

    fn edits_request<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<Option<T>> {
        let resp = request
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .timeout(EDITS_TIMEOUT)
            .send()
            .context("failed to contact sync service")?;
        let status = resp.status();
        if status.is_success() {
            let answer = resp.json().context("failed to parse the answer")?;
            return Ok(Some(answer));
        }
        let body = resp.json::<ApiErrorBody>().ok();
        if has_no_curation(status, body.as_ref()) {
            return Ok(None);
        }
        bail!(
            "HTTP {status}{}",
            body.map(|b| format!(": {}", b.error)).unwrap_or_default()
        )
    }

    // ── Internal helpers ──────────────────────────────────────────

    fn authed_get(&self, path: &str) -> Result<reqwest::blocking::Response> {
        self.http
            .get(format!("{}{}", self.api_url, path))
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .send()
            .with_context(|| format!("GET {} failed", path))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Read the root certificates of the PEM file at `[service] ca_file`.
/// An unreadable file, or a file with no certificate, is an error.
fn load_ca_file(path: &Path) -> Result<Vec<reqwest::Certificate>> {
    let pem = std::fs::read(path)
        .with_context(|| format!("failed to read CA file {}", path.display()))?;
    let certs = reqwest::Certificate::from_pem_bundle(&pem)
        .with_context(|| format!("failed to parse CA file {}", path.display()))?;
    if certs.is_empty() {
        bail!("CA file {} holds no PEM certificate", path.display());
    }
    Ok(certs)
}

/// Whether an error answer to a request about edits means that the service has no
/// curation routes. The gateway of an older cloud refuses an unknown route with
/// 403, and its body is not an error of the service. An older site answers 404
/// with the detail `unknown route`. A missing agent is a 404 too.
fn has_no_curation(status: StatusCode, body: Option<&ApiErrorBody>) -> bool {
    match status {
        StatusCode::FORBIDDEN => body.is_none(),
        StatusCode::NOT_FOUND => body.and_then(|b| b.detail.as_deref()) == Some("unknown route"),
        _ => false,
    }
}

/// Check that a response has the expected status code.
/// Consumes the response on error to include the body in the message.
fn check_status(
    resp: &reqwest::blocking::Response,
    expected: StatusCode,
    operation: &str,
) -> Result<()> {
    if resp.status() == expected {
        return Ok(());
    }

    // Special cases
    if resp.status() == StatusCode::NOT_FOUND {
        bail!("{}: not found (HTTP 404)", operation);
    }
    if resp.status() == StatusCode::UNAUTHORIZED {
        bail!(
            "{}: authentication failed (HTTP 401). Check your API key in ~/.alf/config.toml",
            operation
        );
    }

    // For other errors, we can't read the body here because we have a reference.
    // The caller will see the status in reqwest's json() error if parsing fails.
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, DefaultsConfig, ServiceConfig};

    fn config_with_key() -> Config {
        Config {
            service: ServiceConfig {
                api_url: "https://api.test.example.com".into(),
                api_key: "alf_test_key_123".into(),
                ca_file: None,
            },
            defaults: DefaultsConfig::default(),
            agents: Vec::new(),
        }
    }

    fn config_without_key() -> Config {
        Config {
            service: ServiceConfig {
                api_url: "https://api.test.example.com".into(),
                api_key: "".into(),
                ca_file: None,
            },
            defaults: DefaultsConfig::default(),
            agents: Vec::new(),
        }
    }

    #[test]
    fn from_config_requires_api_key() {
        let err = ApiClient::from_config(&config_without_key()).unwrap_err();
        assert!(err.to_string().contains("No API key"));
    }

    #[test]
    fn from_config_succeeds_with_key() {
        let client = ApiClient::from_config(&config_with_key());
        assert!(client.is_ok());
    }

    #[test]
    fn api_url_trailing_slash_stripped() {
        let mut config = config_with_key();
        config.service.api_url = "https://api.example.com/v1/".into();
        let client = ApiClient::from_config(&config).unwrap();
        assert_eq!(client.api_url, "https://api.example.com/v1");
    }

    #[test]
    fn direct_upload_limit_is_4_000_000_bytes() {
        assert!(uses_direct_upload(4_000_000));
        assert!(!uses_direct_upload(4_000_001));
    }

    const TEST_CA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/test-ca.pem");

    #[test]
    fn ca_file_valid_pem_loads() {
        assert_eq!(load_ca_file(Path::new(TEST_CA)).unwrap().len(), 1);
        let mut config = config_with_key();
        config.service.ca_file = Some(TEST_CA.into());
        assert!(ApiClient::from_config(&config).is_ok());
    }

    #[test]
    fn ca_file_missing_is_an_error_that_names_the_path() {
        let mut config = config_with_key();
        config.service.ca_file = Some("/nonexistent/alf-site-ca.pem".into());
        let err = ApiClient::from_config(&config).unwrap_err();
        assert!(
            format!("{err:#}").contains("/nonexistent/alf-site-ca.pem"),
            "{err:#}"
        );
    }

    #[test]
    fn ca_file_without_a_valid_certificate_is_an_error_that_names_the_path() {
        let dir = tempfile::TempDir::new().unwrap();

        // No PEM certificate block at all.
        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "not a certificate\n").unwrap();
        // A certificate block whose content is not a certificate.
        let junk = dir.path().join("junk.pem");
        std::fs::write(
            &junk,
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        )
        .unwrap();

        for path in [empty, junk] {
            let mut config = config_with_key();
            config.service.ca_file = Some(path.display().to_string());
            let err = ApiClient::from_config(&config).unwrap_err();
            assert!(
                format!("{err:#}").contains(&path.display().to_string()),
                "{err:#}"
            );
        }
    }

    #[test]
    fn which_answers_mean_that_the_service_has_no_curation() {
        for (status, body, none) in [
            // The gateway of the cloud, for a route that it does not know.
            (403, r#"{"message":"Missing Authentication Token"}"#, true),
            (403, "<html>Forbidden</html>", true),
            // A key without the scope of the route.
            (403, r#"{"error":"forbidden","detail":"scope"}"#, false),
            (
                404,
                r#"{"error":"not_found","detail":"unknown route"}"#,
                true,
            ),
            (404, r#"{"error":"not_found","detail":"agent x"}"#, false),
            (404, r#"{"error":"not_found"}"#, false),
            (404, "", false),
            (401, "", false),
            (500, "", false),
        ] {
            let parsed = serde_json::from_str(body).ok();
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(has_no_curation(status, parsed.as_ref()), none, "{body}");
        }
    }

    #[test]
    fn delete_agent_response_deserializes() {
        let j = r#"{"deleted":true,"objects_removed":42}"#;
        let r: DeleteAgentResponse = serde_json::from_str(j).unwrap();
        assert!(r.deleted);
        assert_eq!(r.objects_removed, 42);
    }
}
