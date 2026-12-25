//! HTTP sync transport client for sorrel-hub (see sorrel-protocol sync-transport spec).
//!
//! Development requests send `x-sorrel-acting-principal` as a JSON string.
//! Authenticated requests carry a bearer token: `SORREL_HUB_TOKEN` when set,
//! otherwise the credential `sorrel login` stored for exactly this Hub URL.

use std::io;

use serde_json::{json, Value};
use sorrel_core::{
    collect_closure, parse_object_id_hex, read_blob, read_snapshot, read_tree, EntryType,
    FileObjectStore, ObjectId, ObjectKind, ObjectStore, ObjectStoreError,
};

use crate::repo::{self, Head, Remote};

/// Default acting principal for local development calls.
pub const DEFAULT_ACTING_PRINCIPAL: &str = r#"{"type":"user","id":"local"}"#;

/// Environment variable used for a Hub OIDC/WorkOS bearer access token.
pub const HUB_TOKEN_ENV: &str = "SORREL_HUB_TOKEN";

/// Bootstrap grant ids recognized by sorrel-hub's local trusted-grant map
/// (`SORREL_HUB_BOOTSTRAP_GRANTS=1`, opt-in). Matching Hub constants live in
/// `sorrel-hub/src/bootstrap-grants.js`.
pub const BOOTSTRAP_OBJECT_WRITE_GRANT_ID: &str = "grant_local_object_write";
pub const BOOTSTRAP_REF_WRITE_GRANT_ID: &str = "grant_local_ref_write";

/// Result summary from a push operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushResult {
    /// Remote name that was updated.
    pub remote: String,
    /// Ref name advanced on the remote.
    pub ref_name: String,
    /// Local snapshot id that was pushed.
    pub snapshot: String,
    /// Number of objects uploaded.
    pub uploaded: usize,
}

/// Result summary from a pull operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullResult {
    /// Remote name fetched from.
    pub remote: String,
    /// Ref name read on the remote.
    pub ref_name: String,
    /// Validated remote snapshot id for the caller to check out.
    pub snapshot: String,
    /// Number of objects downloaded.
    pub downloaded: usize,
}

/// Low-level sync HTTP client bound to one remote repository.
pub struct SyncClient {
    base_url: String,
    /// The remote's logical repository id, encoded as one URL path segment.
    repo_segment: String,
    agent: ureq::Agent,
    principal_header: String,
    bearer_token: Option<String>,
}

impl SyncClient {
    /// Builds a client for `remote` using a fresh ureq agent and the bearer
    /// token for that Hub (`SORREL_HUB_TOKEN`, else the stored login).
    ///
    /// # Errors
    ///
    /// Returns an error when stored credentials exist but cannot be used safely.
    pub fn new(remote: &Remote) -> io::Result<Self> {
        let (_, token) = hub_base_and_token(&remote.url)?;
        Self::with_auth(remote, DEFAULT_ACTING_PRINCIPAL, token.as_deref())
    }

    /// Builds a client with a custom acting-principal JSON header value.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid remote URL or repository id.
    pub fn with_principal(remote: &Remote, principal_header: &str) -> io::Result<Self> {
        Self::with_auth(remote, principal_header, None)
    }

    /// Builds a client with explicit development principal and bearer token.
    ///
    /// Requests go to `<canonical Hub URL>/<repository id>/…`: the same
    /// normalized URL used to look up stored credentials, and the repository
    /// id encoded as exactly one path segment, so a token never leaves its Hub
    /// path.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid remote URL or repository id.
    pub fn with_auth(
        remote: &Remote,
        principal_header: &str,
        bearer_token: Option<&str>,
    ) -> io::Result<Self> {
        let base_url = canonical_hub_base(&remote.url)?;
        let repo_segment = repo_path_segment(&remote.repo_id)?;
        Ok(Self {
            base_url,
            repo_segment,
            agent: ureq::Agent::new(),
            principal_header: principal_header.to_owned(),
            bearer_token: bearer_token.map(str::to_owned),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}/{}", self.base_url, self.repo_segment, path)
    }

    fn get_json(&self, path: &str) -> io::Result<Value> {
        let url = self.url(path);
        let request = apply_hub_authorization(self.agent.get(&url), self.bearer_token.as_deref());
        let response = request
            .call()
            .map_err(|error| http_error(error, &url, self.bearer_token.as_deref()))?;
        response
            .into_json()
            .map_err(|error| io::Error::other(error.to_string()))
    }

    fn post_json(&self, path: &str, body: &Value) -> io::Result<Value> {
        let url = self.url(path);
        let request = self
            .agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("x-sorrel-acting-principal", &self.principal_header);
        let response = apply_hub_authorization(request, self.bearer_token.as_deref())
            .send_json(body)
            .map_err(|error| http_error(error, &url, self.bearer_token.as_deref()))?;
        response
            .into_json()
            .map_err(|error| io::Error::other(error.to_string()))
    }

    /// `GET .../refs` — list remote ref heads.
    pub fn list_refs(&self) -> io::Result<Value> {
        self.get_json("refs")
    }

    /// `POST .../objects/missing` — objects the remote needs to reach `want`
    /// (a snapshot id) given the object ids in `have`.
    pub fn post_missing(&self, want: &ObjectId, have: &[ObjectId]) -> io::Result<Value> {
        let body = json!({
            "want": [want.to_hex()],
            "have": have.iter().map(|id| id.to_hex()).collect::<Vec<_>>(),
        });
        self.post_json("objects/missing", &body)
    }

    /// `POST .../objects` — upload many objects in one request.
    pub fn upload_objects(&self, items: &[(&ObjectId, &[u8])]) -> io::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let objects: Vec<Value> = items
            .iter()
            .map(|(id, bytes)| {
                json!({
                    "id": id.to_hex(),
                    "bytes": base64_encode(bytes),
                })
            })
            .collect();
        self.post_json(
            "objects",
            &json!({
                "objects": objects,
                "grantRefs": [],
            }),
        )?;
        Ok(())
    }

    /// `GET .../objects/{id}` — download one object as `{ id, bytes }` (base64),
    /// per the sync-transport spec. Verifies the response id matches the request.
    pub fn download_object(&self, id: &ObjectId) -> io::Result<Vec<u8>> {
        let value = self.get_json(&format!("objects/{}", id.to_hex()))?;
        let response_id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing object `id`"))?;
        if response_id != id.to_hex() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("object response id mismatch: expected {id}, got {response_id}"),
            ));
        }
        let encoded = value
            .get("bytes")
            .and_then(Value::as_str)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing object `bytes`"))?;
        base64_decode(encoded)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid base64 in `bytes`"))
    }

    /// `POST .../refs/{name}` — advance a remote ref to `snapshot` (`force` only false for now).
    ///
    /// `ref_name` must follow the Hub ref grammar ([`validate_ref_name`]); it is
    /// sent as one path segment, with slashes (e.g. `lane/main`) encoded.
    pub fn advance_ref(
        &self,
        ref_name: &str,
        snapshot: &ObjectId,
        force: bool,
    ) -> io::Result<Value> {
        let body = json!({
            "snapshot": snapshot.to_hex(),
            "force": force,
            "grantRefs": [],
        });
        validate_ref_name(ref_name)?;
        self.post_json(&format!("refs/{}", encode_path_segment(ref_name)), &body)
    }
}

/// Canonical Hub base URL for a remote: the normalized URL that stored
/// credentials are keyed by. Every Hub request is built from it.
pub(crate) fn canonical_hub_base(remote_url: &str) -> io::Result<String> {
    crate::credentials::normalize_hub_url(remote_url)
        .map_err(|error| io::Error::new(error.kind(), format!("remote URL is not usable: {error}")))
}

/// Canonical Hub base URL and bearer token for a remote URL. The token is
/// `SORREL_HUB_TOKEN` when set; otherwise the credential `sorrel login` stored
/// for exactly this canonical URL. Build requests only from the returned base.
pub(crate) fn hub_base_and_token(remote_url: &str) -> io::Result<(String, Option<String>)> {
    let base = canonical_hub_base(remote_url)?;
    if let Some(token) = std::env::var(HUB_TOKEN_ENV)
        .ok()
        .and_then(|token| normalize_hub_token(&token).map(str::to_owned))
    {
        return Ok((base, Some(token)));
    }
    let token = crate::credentials::lookup(&base)?.map(|credential| credential.token);
    Ok((base, token))
}

/// Encode a remote's repository id as exactly one URL path segment.
///
/// Remotes store the logical id (`repo_…` or `sorrel://…`), or a spelling that
/// is already percent-encoded for a URL path; both are decoded to the logical
/// id and re-encoded, the way the Hub decodes its first path segment. Ids that
/// cannot be a single segment (empty, `.`, `..`, control characters or broken
/// encoding) are refused before any request carries a token.
fn repo_path_segment(repo_id: &str) -> io::Result<String> {
    Ok(encode_path_segment(&logical_repo_id(repo_id)?))
}

/// The id the Hub knows a remote's repository by, however the remote spells it.
pub(crate) fn logical_repo_id(repo_id: &str) -> io::Result<String> {
    let invalid = |reason: &str| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("remote repository id {repo_id:?} is not valid: {reason}"),
        )
    };
    let logical =
        percent_decode(repo_id).ok_or_else(|| invalid("it is not valid percent-encoded UTF-8"))?;
    if logical.is_empty() || logical == "." || logical == ".." {
        return Err(invalid(
            "it must name one repository (for example repo_abc123)",
        ));
    }
    if logical.chars().any(char::is_control) {
        return Err(invalid("it contains control characters"));
    }
    Ok(logical)
}

/// Validate a ref name against the Hub grammar: `/`-separated segments that
/// each start with a letter or digit and continue with letters, digits, `.`,
/// `_` or `-`. Checked before any request, so a ref name cannot move a request
/// (and its token) to another path.
pub(crate) fn validate_ref_name(name: &str) -> io::Result<()> {
    let valid_segment = |segment: &str| {
        let mut bytes = segment.bytes();
        bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    if name.split('/').all(valid_segment) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "ref name {name:?} is not valid; use `/`-separated parts that start with a letter or digit and contain only letters, digits, `.`, `_` and `-` (for example lane/main)"
            ),
        ))
    }
}

/// Percent-encode everything except RFC 3986 unreserved characters, so the
/// value is exactly one URL path segment.
fn encode_path_segment(value: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Decode `%XX` escapes; `None` for a malformed escape or non-UTF-8 result.
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            decoded.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

pub(crate) fn apply_hub_authorization(
    request: ureq::Request,
    bearer_token: Option<&str>,
) -> ureq::Request {
    match hub_authorization_value(bearer_token) {
        Some(value) => request.set("Authorization", &value),
        None => request,
    }
}

fn hub_authorization_value(token: Option<&str>) -> Option<String> {
    token
        .and_then(normalize_hub_token)
        .map(|token| format!("Bearer {token}"))
}

fn normalize_hub_token(token: &str) -> Option<&str> {
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// Pushes `local_snapshot_id` to `remote` ref `ref_name`.
pub fn push(
    store: &FileObjectStore,
    remote: &Remote,
    remote_name: &str,
    ref_name: &str,
    local_snapshot_id: &ObjectId,
    principal_header: Option<&str>,
) -> io::Result<PushResult> {
    validate_ref_name(ref_name)?;
    let client = match principal_header {
        Some(header) => SyncClient::with_principal(remote, header)?,
        None => SyncClient::new(remote)?,
    };

    let uploaded = upload_snapshot_delta(&client, store, ref_name, local_snapshot_id)?;
    client.advance_ref(ref_name, local_snapshot_id, false)?;

    Ok(PushResult {
        remote: remote_name.to_owned(),
        ref_name: ref_name.to_owned(),
        snapshot: local_snapshot_id.to_hex(),
        uploaded,
    })
}

/// Uploads snapshot objects using a remote ref as a read-only transfer baseline.
pub fn upload_snapshot_delta(
    client: &SyncClient,
    store: &FileObjectStore,
    baseline_ref: &str,
    local_snapshot_id: &ObjectId,
) -> io::Result<usize> {
    let refs = client.list_refs()?;
    let remote_snapshot = ref_snapshot_hex(&refs, baseline_ref);

    let remote_have_id: Option<ObjectId> = match remote_snapshot.as_deref() {
        Some(hex) if !hex.is_empty() => Some(parse_object_id(hex)?),
        _ => None,
    };

    // The remote cannot walk the closure of a snapshot it does not yet have, so
    // `POST /objects/missing` for a fresh push only reports the snapshot id
    // itself. Compute the full local closure of what we want to push and
    // subtract the objects the remote already has (the closure reachable from
    // the remote ref snapshot, when we hold it locally). Upload the difference.
    let mut want_closure = local_closure(store, local_snapshot_id)?;
    if let Some(remote_id) = remote_have_id {
        if store.has(&remote_id).map_err(store_io)? {
            let remote_closure: std::collections::BTreeSet<ObjectId> =
                local_closure(store, &remote_id)?.into_iter().collect();
            want_closure.retain(|id| !remote_closure.contains(id));
        }
    }

    // Send the remote-known snapshot as `have` so a resumed push (remote already
    // holds part of the closure) does not re-upload objects it reports present.
    let remote_have: Vec<ObjectId> = remote_have_id.into_iter().collect();
    let remote_missing: std::collections::BTreeSet<ObjectId> =
        parse_missing_ids(&client.post_missing(local_snapshot_id, &remote_have)?)?
            .into_iter()
            .collect();
    // Union of (closure we must seed) and (ids the remote explicitly asked for).
    let mut upload_ids: Vec<ObjectId> = want_closure;
    for id in remote_missing {
        if !upload_ids.contains(&id) {
            upload_ids.push(id);
        }
    }

    upload_object_ids(client, store, &upload_ids)
}

/// Uploads an immutable comparison baseline without advancing or creating any ref.
/// Content-addressed uploads are idempotent, including objects shared with the source.
pub fn upload_snapshot_closure(
    store: &FileObjectStore,
    remote: &Remote,
    snapshot_id: &ObjectId,
) -> io::Result<usize> {
    let client = SyncClient::new(remote)?;
    let object_ids = local_closure(store, snapshot_id)?;
    upload_object_ids(&client, store, &object_ids)
}

fn upload_object_ids(
    client: &SyncClient,
    store: &FileObjectStore,
    object_ids: &[ObjectId],
) -> io::Result<usize> {
    let mut batch = Vec::with_capacity(object_ids.len());
    for id in object_ids {
        batch.push((*id, store.read(id).map_err(store_io)?));
    }
    let upload_items: Vec<(&ObjectId, &[u8])> = batch
        .iter()
        .map(|(id, bytes)| (id, bytes.as_slice()))
        .collect();
    client.upload_objects(&upload_items)?;
    Ok(upload_items.len())
}

/// Downloads and verifies a remote snapshot without changing local refs or files.
pub fn fetch(
    store: &FileObjectStore,
    remote: &Remote,
    remote_name: &str,
    ref_name: &str,
    principal_header: Option<&str>,
) -> io::Result<PullResult> {
    let client = match principal_header {
        Some(header) => SyncClient::with_principal(remote, header)?,
        None => SyncClient::new(remote)?,
    };

    let refs = client.list_refs()?;
    let remote_hex = ref_snapshot_hex(&refs, ref_name)
        .ok_or_else(|| io::Error::other(format!("remote ref `{ref_name}` not found")))?;

    let remote_snapshot = parse_object_id(&remote_hex)?;
    let head = repo::load_head()?.ok_or_else(|| io::Error::other("missing HEAD pointer"))?;

    // Let the remote compute which objects we still need: send the remote
    // snapshot as `want` and everything we can already reach locally as `have`.
    // The local store cannot walk the remote closure itself (it may lack those
    // objects), so negotiation happens server-side.
    let local_have = match head_snapshot_id(&head)? {
        Some(local) => local_closure(store, &local)?,
        None => Vec::new(),
    };
    let missing_response = client.post_missing(&remote_snapshot, &local_have)?;
    let missing_ids = parse_missing_ids(&missing_response)?;

    let mut downloaded = 0usize;
    for id in missing_ids {
        if store.has(&id).map_err(store_io)? {
            continue;
        }
        let bytes = client.download_object(&id)?;
        let written = store.write(&bytes).map_err(store_io)?;
        if written != id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("downloaded object id mismatch: expected {id}, got {written}"),
            ));
        }
        downloaded += 1;
    }

    // Verify the downloaded closure even when the server reports no missing ids.
    validate_pull_snapshot(store, remote_snapshot)?;
    if let Some(local) = head_snapshot_id(&head)? {
        let initial = sorrel_core::read_snapshot(store, &local).map_err(io::Error::other)?;
        let empty_initial = initial.parents.is_empty()
            && sorrel_core::read_tree(store, &initial.root_tree.id)
                .map_err(io::Error::other)?
                .entries
                .is_empty();
        if !empty_initial
            && !sorrel_core::is_descendant(store, local, remote_snapshot)
                .map_err(io::Error::other)?
        {
            return Err(io::Error::other(
                "remote history is not a fast-forward; local HEAD is preserved",
            ));
        }
    }

    Ok(PullResult {
        remote: remote_name.to_owned(),
        ref_name: ref_name.to_owned(),
        snapshot: remote_snapshot.to_hex(),
        downloaded,
    })
}

/// Downloads and validates without changing HEAD or the working tree.
/// The caller must restore successfully before publishing the returned snapshot.
pub fn pull(
    store: &FileObjectStore,
    remote: &Remote,
    remote_name: &str,
    ref_name: &str,
    principal_header: Option<&str>,
) -> io::Result<PullResult> {
    fetch(store, remote, remote_name, ref_name, principal_header)
}

fn validate_pull_snapshot(store: &FileObjectStore, root: ObjectId) -> io::Result<()> {
    let mut snapshots = vec![root];
    let mut trees = Vec::new();
    let mut seen_snapshots = std::collections::BTreeSet::new();
    let mut seen_trees = std::collections::BTreeSet::new();
    let mut seen_blobs = std::collections::BTreeSet::new();
    while let Some(id) = snapshots.pop() {
        if !seen_snapshots.insert(id) {
            continue;
        }
        let snapshot = read_snapshot(store, &id).map_err(snapshot_io)?;
        if snapshot.root_tree.kind != ObjectKind::Tree
            || snapshot
                .parents
                .iter()
                .any(|parent| parent.kind != ObjectKind::Snapshot)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid snapshot object reference kind",
            ));
        }
        trees.push(snapshot.root_tree.id);
        snapshots.extend(snapshot.parents.into_iter().map(|parent| parent.id));
    }
    while let Some(id) = trees.pop() {
        if !seen_trees.insert(id) {
            continue;
        }
        for entry in read_tree(store, &id).map_err(snapshot_io)?.entries {
            match (entry.entry_type, entry.object.kind) {
                (EntryType::Directory, ObjectKind::Tree) => trees.push(entry.object.id),
                (EntryType::File, ObjectKind::Blob) => {
                    if seen_blobs.insert(entry.object.id) {
                        read_blob(store, &entry.object.id).map_err(snapshot_io)?;
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid tree object reference kind",
                    ))
                }
            }
        }
    }
    Ok(())
}

fn snapshot_io(error: sorrel_core::SnapshotError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// Collects the object closure for a snapshot id in the local store.
///
/// Returns the ids sorted (from the engine's [`collect_closure`]). Used to build
/// the `have` hint for the remote during pull negotiation.
pub fn local_closure(store: &FileObjectStore, root: &ObjectId) -> io::Result<Vec<ObjectId>> {
    let closure = collect_closure(store, &[*root]).map_err(transport_io)?;
    Ok(closure.into_iter().collect())
}

fn head_snapshot_id(head: &Head) -> io::Result<Option<ObjectId>> {
    if head.snapshot.is_empty() {
        return Ok(None);
    }
    parse_object_id(&head.snapshot).map(Some)
}

fn parse_object_id(hex: &str) -> io::Result<ObjectId> {
    parse_object_id_hex(hex)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))
}

/// Maps an object-store error into an `io::Error` for the sync surface.
fn store_io(error: ObjectStoreError) -> io::Error {
    io::Error::other(error.to_string())
}

/// Maps a transport error into an `io::Error` for the sync surface.
fn transport_io(error: sorrel_core::TransportError) -> io::Error {
    io::Error::other(error.to_string())
}

/// Reads a named ref's snapshot hex from a Hub `GET /refs` payload.
///
/// Protocol shape is `{ "refs": [ { "name", "snapshot" }, ... ] }`. An older
/// object map shape (`{ "refs": { "<name>": { "snapshot" } } }`) is still
/// accepted for compatibility with early mocks.
fn ref_snapshot_hex(value: &Value, ref_name: &str) -> Option<String> {
    let refs = value.get("refs")?;
    if let Some(entries) = refs.as_array() {
        for entry in entries {
            let name = entry.get("name").and_then(Value::as_str)?;
            if name == ref_name {
                return entry
                    .get("snapshot")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }
        return None;
    }

    refs.as_object()
        .and_then(|map| map.get(ref_name))
        .and_then(Value::as_object)
        .and_then(|entry| entry.get("snapshot"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn parse_missing_ids(value: &Value) -> io::Result<Vec<ObjectId>> {
    let ids = value
        .get("missing")
        .and_then(Value::as_array)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing `missing` array"))?;
    ids.iter()
        .map(|entry| {
            let hex = entry.as_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "missing id must be string")
            })?;
            parse_object_id(hex)
        })
        .collect()
}

fn http_error(error: ureq::Error, request_url: &str, bearer_token: Option<&str>) -> io::Error {
    if let ureq::Error::Status(401, _) = &error {
        let hint = format!(
            "Hub authentication required; run `sorrel login <hub-url>` or set {HUB_TOKEN_ENV}"
        );
        return io::Error::other(match crate::hub::display_url(request_url, bearer_token) {
            Some(url) => format!("{url}: {hint}"),
            None => hint,
        });
    }
    crate::hub::http_error(error, request_url, bearer_token)
}

fn base64_decode(encoded: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some(u32::from(byte - b'A')),
            b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let stripped: Vec<u8> = encoded
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if !stripped.len().is_multiple_of(4) {
        return None;
    }

    let mut out = Vec::with_capacity(stripped.len() / 4 * 3);
    for chunk in stripped.chunks(4) {
        let padding = chunk.iter().rev().take_while(|&&byte| byte == b'=').count();
        if padding > 2 || chunk[..4 - padding].contains(&b'=') {
            return None;
        }
        let mut triple: u32 = 0;
        for &byte in &chunk[..4 - padding] {
            triple = (triple << 6) | value(byte)?;
        }
        triple <<= 6 * padding as u32;
        out.push((triple >> 16) as u8);
        if padding < 2 {
            out.push((triple >> 8) as u8);
        }
        if padding == 0 {
            out.push(triple as u8);
        }
    }
    Some(out)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn pull_validation_rejects_incomplete_and_invalid_object_closures() {
        use sorrel_core::{
            write_snapshot, write_tree, EntryMode, ObjectRef, SnapshotOptions, TreeEntry,
        };

        for invalid in [
            "root",
            "tree",
            "blob",
            "blob_kind",
            "ancestor",
            "corrupt_blob",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let store = FileObjectStore::new(directory.path()).unwrap();
            let missing = ObjectId::for_bytes(b"missing object");
            if invalid == "root" {
                assert!(validate_pull_snapshot(&store, missing).is_err());
                continue;
            }
            let blob = sorrel_core::write_blob(&store, b"file content").unwrap();
            let blob_id = match invalid {
                "blob" => missing,
                "blob_kind" => store.write(b"not a Sorrel blob").unwrap(),
                _ => blob.id,
            };
            let tree = write_tree(
                &store,
                vec![TreeEntry {
                    name: "file".to_owned(),
                    path: "file".into(),
                    entry_type: EntryType::File,
                    object: ObjectRef::new(ObjectKind::Blob, blob_id),
                    mode: EntryMode::Normal,
                    size: Some(blob.size()),
                    content_hash: Some(blob.content_hash),
                }],
            )
            .unwrap();
            let mut options = SnapshotOptions::new("repo_pull_validation");
            if invalid == "ancestor" {
                options
                    .parents
                    .push(ObjectRef::new(ObjectKind::Snapshot, missing));
            }
            let snapshot = write_snapshot(
                &store,
                if invalid == "tree" { missing } else { tree.id },
                options,
            )
            .unwrap();
            if invalid == "corrupt_blob" {
                let hex = blob.id.to_hex();
                std::fs::write(
                    directory
                        .path()
                        .join("objects")
                        .join(&hex[..2])
                        .join(&hex[2..]),
                    b"corrupt",
                )
                .unwrap();
            }
            assert!(
                validate_pull_snapshot(&store, snapshot.id).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn pull_validation_checks_typed_refs_and_ancestor_blobs() {
        use sorrel_core::{
            write_snapshot, write_tree, EntryMode, ObjectRef, SnapshotOptions, TreeEntry,
        };

        let directory = tempfile::tempdir().unwrap();
        let store = FileObjectStore::new(directory.path()).unwrap();
        let missing = ObjectId::for_bytes(b"missing ancestor blob");
        for kind in [ObjectKind::Blob, ObjectKind::Tree] {
            let tree = write_tree(
                &store,
                vec![TreeEntry {
                    name: "file".to_owned(),
                    path: "file".into(),
                    entry_type: EntryType::File,
                    object: ObjectRef::new(kind, missing),
                    mode: EntryMode::Normal,
                    size: None,
                    content_hash: None,
                }],
            )
            .unwrap();
            let ancestor = write_snapshot(&store, tree.id, SnapshotOptions::new("repo")).unwrap();
            let mut options = SnapshotOptions::new("repo");
            options
                .parents
                .push(ObjectRef::new(ObjectKind::Snapshot, ancestor.id));
            let tip =
                write_snapshot(&store, write_tree(&store, vec![]).unwrap().id, options).unwrap();
            assert!(validate_pull_snapshot(&store, tip.id).is_err());
        }
    }

    #[test]
    fn base64_roundtrip_length() {
        let encoded = base64_encode(b"hello");
        assert_eq!(encoded, "aGVsbG8=");
    }

    #[test]
    fn base64_decode_round_trips_various_lengths() {
        for input in [&b""[..], b"a", b"ab", b"abc", b"abcd", b"hello sorrel!"] {
            let encoded = base64_encode(input);
            assert_eq!(base64_decode(&encoded).as_deref(), Some(input));
        }
    }

    #[test]
    fn base64_decode_rejects_invalid_input() {
        assert_eq!(base64_decode("abc"), None);
        assert_eq!(base64_decode("a=bc"), None);
        assert_eq!(base64_decode("!!!!"), None);
    }

    #[test]
    fn bearer_authorization_trims_non_empty_tokens() {
        for (token, expected) in [
            (Some("  access-token  "), Some("Bearer access-token")),
            (Some("  "), None),
            (None, None),
        ] {
            let request = apply_hub_authorization(ureq::get("http://localhost"), token);
            assert_eq!(request.header("Authorization"), expected);
        }
    }

    #[test]
    fn sync_writes_do_not_send_local_bootstrap_grants_to_hosted_hubs() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                loop {
                    let count = stream.read(&mut chunk).unwrap();
                    assert!(count > 0, "request ended before its body");
                    request.extend_from_slice(&chunk[..count]);
                    let Some(start) = request.windows(4).position(|part| part == b"\r\n\r\n")
                    else {
                        continue;
                    };
                    let header = String::from_utf8_lossy(&request[..start]).to_ascii_lowercase();
                    let length: usize = header
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .unwrap()
                        .trim()
                        .parse()
                        .unwrap();
                    if request.len() < start + 4 + length {
                        continue;
                    }
                    let body: Value =
                        serde_json::from_slice(&request[start + 4..start + 4 + length]).unwrap();
                    assert_eq!(body["grantRefs"], json!([]));
                    break;
                }
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
            }
        });
        let remote = Remote {
            url: format!("http://{address}"),
            repo_id: "repo_hosted".to_owned(),
        };
        let client = SyncClient::with_auth(
            &remote,
            DEFAULT_ACTING_PRINCIPAL,
            Some("synthetic-test-token"),
        )
        .unwrap();
        let id = ObjectId::for_bytes(b"fixture");
        client.upload_objects(&[(&id, b"fixture")]).unwrap();
        client.advance_ref("HEAD", &id, false).unwrap();
        server.join().unwrap();
    }

    /// Serves one canned HTTP response to a single `list_refs` request made
    /// with `token`, keeps the connection open until `hold` elapses, and
    /// returns the client's error message plus how long the client took.
    fn list_refs_error(
        response: Vec<u8>,
        hold: std::time::Duration,
        token: Option<&str>,
    ) -> (String, std::time::Duration) {
        list_refs_error_after(vec![response], hold, token)
    }

    /// Serves one response per connection, in order, then holds the last one.
    fn list_refs_error_after(
        responses: Vec<Vec<u8>>,
        hold: std::time::Duration,
        token: Option<&str>,
    ) -> (String, std::time::Duration) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let server = thread::spawn(move || {
            // The last connection stays open until `hold` ends, so a stalled
            // body really stalls instead of ending at EOF.
            let mut last_stream = None;
            for response in responses {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut chunk).expect("read request");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                stream.write_all(&response).expect("write response");
                stream.flush().expect("flush response");
                last_stream = Some(stream);
            }
            thread::sleep(hold);
            drop(last_stream);
        });

        let remote = Remote {
            url: format!("http://{address}"),
            repo_id: "repo_errors".to_owned(),
        };
        let client = SyncClient::with_auth(&remote, DEFAULT_ACTING_PRINCIPAL, token)
            .expect("build sync client");
        let started = std::time::Instant::now();
        let error = client.list_refs().expect_err("error status must fail");
        let elapsed = started.elapsed();
        server.join().expect("test server joins");
        (error.to_string(), elapsed)
    }

    fn http_response(status: &str, content_type: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn sync_errors_keep_the_hub_error_message() {
        let (message, _) = list_refs_error(
            http_response(
                "409 Conflict",
                "application/json",
                r#"{"error":{"code":"ref_conflict","message":"ref HEAD moved; pull before pushing","details":{"ref":"HEAD"}}}"#,
            ),
            std::time::Duration::ZERO,
            None,
        );
        assert!(message.contains("409"), "{message}");
        assert!(message.contains("/repo_errors/refs"), "{message}");
        assert!(
            message.ends_with(": ref HEAD moved; pull before pushing"),
            "{message}"
        );
    }

    #[test]
    fn sync_errors_neutralize_terminal_control_characters() {
        let unsafe_char = |c: char| c.is_control() || ('\u{202a}'..='\u{202e}').contains(&c);
        let (message, _) = list_refs_error(
            http_response(
                "400 Bad Request",
                "application/json",
                r#"{"error":{"code":"bad","message":"\u001b[2Jbad\r\nsorrel: forged\u202e"}}"#,
            ),
            std::time::Duration::ZERO,
            None,
        );
        assert!(message.contains("400"), "{message}");
        assert!(message.contains("bad"), "{message}");
        assert!(!message.chars().any(unsafe_char), "{message:?}");

        let (message, _) = list_refs_error(
            http_response(
                "400 Bad\x1b[31m Request",
                "text/plain",
                "\x1b[2Jplain\r\nsorrel: forged line",
            ),
            std::time::Duration::ZERO,
            None,
        );
        assert!(message.contains("400"), "{message}");
        assert!(!message.chars().any(unsafe_char), "{message:?}");
    }

    #[test]
    fn sync_errors_do_not_reflect_the_bearer_token_or_raw_bodies() {
        let (message, _) = list_refs_error(
            http_response(
                "500 Internal Server Error",
                "application/json",
                r#"{"error":{"code":"boom","message":"bad header Authorization: Bearer secret-token-123"}}"#,
            ),
            std::time::Duration::ZERO,
            Some("secret-token-123"),
        );
        assert!(message.contains("500"), "{message}");
        assert!(message.contains("bad header"), "{message}");
        assert!(!message.contains("secret-token-123"), "{message}");

        let (message, _) = list_refs_error(
            http_response(
                "502 Bad Gateway",
                "text/plain",
                "upstream echo: authorization: Bearer proxy-secret",
            ),
            std::time::Duration::ZERO,
            Some("other-token"),
        );
        assert!(message.contains("502"), "{message}");
        assert!(!message.contains("proxy-secret"), "{message}");
    }

    #[test]
    fn sync_errors_name_the_request_url_not_a_redirect_target() {
        // The redirect target echoes the token; only the requested URL is shown.
        let redirect = |status: &str| {
            format!(
                "HTTP/1.1 {status}\r\nLocation: /echo/secret-token-123/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        };
        for (status, expected) in [
            ("401 Unauthorized", "Hub authentication required"),
            ("500 Internal Server Error", "hub HTTP 500"),
        ] {
            let (message, _) = list_refs_error_after(
                vec![
                    redirect("302 Found"),
                    http_response(status, "text/plain", "nope"),
                ],
                std::time::Duration::ZERO,
                Some("secret-token-123"),
            );
            assert!(message.contains(expected), "{message}");
            assert!(message.contains("/repo_errors/refs"), "{message}");
            assert!(!message.contains("secret-token-123"), "{message}");
            assert!(!message.contains("/echo/"), "{message}");
        }
    }

    #[test]
    fn sync_transport_errors_do_not_reflect_the_bearer_token() {
        // An unparseable redirect target becomes a transport error whose text
        // quotes the server-provided `Location`.
        let (message, _) = list_refs_error(
            b"HTTP/1.1 302 Found\r\nLocation: http://[secret-token-123/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            std::time::Duration::ZERO,
            Some("secret-token-123"),
        );
        assert!(message.contains("Bad redirection"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
        assert!(!message.contains("secret-token-123"), "{message}");
    }

    #[test]
    fn sync_errors_report_the_status_when_the_body_stalls() {
        let (message, elapsed) = list_refs_error(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{\"error\":".to_vec(),
            std::time::Duration::from_secs(6),
            None,
        );
        assert!(message.contains("503"), "{message}");
        assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    }

    #[test]
    fn sync_client_forwards_explicit_bearer_token() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            loop {
                let read = stream.read(&mut chunk).expect("read request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            assert!(request.contains("authorization: bearer test-token\r\n"));

            let body = r#"{"refs":[]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write response");
        });

        let remote = Remote {
            url: format!("http://{address}"),
            repo_id: "repo_auth_test".to_owned(),
        };
        let client =
            SyncClient::with_auth(&remote, DEFAULT_ACTING_PRINCIPAL, Some("test-token")).unwrap();
        let refs = client.list_refs().expect("authenticated request succeeds");
        assert_eq!(refs["refs"], json!([]));
        server.join().expect("test server joins");
    }
}
