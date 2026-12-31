//! Dynamic loader and validator for the shared Artwork Buddy cursor contract.
//!
//! Consumes the immutable, versioned `studio/cursors/contract.json` manifest
//! published by `dcc-mcp/artwork` without hard-coding role rosters or adding
//! any parallel input, scheduling, or authorization path.
//!
//! Safety invariants:
//! - Logical canvas size (`32x32`) and northwest arrow hotspot (`(4, 4)`) are
//!   validated from the contract before any skin is activated.
//! - Relative asset paths are checked for traversal, and every loaded PNG is
//!   verified against its PNG magic header and SHA-256 digest.
//! - `takeover` always hides the Agent portrait and preserves native user
//!   cursor ownership.
//! - Any missing, invalid, or mismatched contract/asset fails closed to the
//!   host's safe pointer fallback without altering routing or permissions.

#![allow(dead_code)]

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

/// Pinned `dcc-mcp/artwork` merge commit containing the shared cursor contract.
pub const ARTWORK_COMMIT: &str = "f97df21b66d0f07a0671643a89e2792c4f60bb84";
/// Pinned SHA-256 digest of `studio/cursors/contract.json` at `ARTWORK_COMMIT`.
pub const ARTWORK_CONTRACT_SHA256: &str =
    "f328c402dbfbd1b558e413e55b12f6df2047e1b748452d30bdbf237c399b1ea3";
/// Pinned SHA-256 digest of the upstream source pack baseline.
pub const ARTWORK_SOURCE_PACK_SHA256: &str =
    "22829455f39dc9d5134c7c6a0038dab46594f340182fad2a868e4c1a695bc869";

pub const REQUIRED_SCHEMA_VERSION: u32 = 1;
pub const REQUIRED_LOGICAL_SIZE: u32 = 32;
pub const REQUIRED_LOGICAL_ANCHOR: [u32; 2] = [4, 4];
pub const CLICK_POSE_DURATION_MS: u64 = 150;
/// Safe upper bound for the final inline overlay HTML passed to WebView2
/// `NavigateToString` (2 MiB hard limit on Windows).
pub const MAX_OVERLAY_HTML_BYTES: usize = 1_800_000;

pub const ARTWORK_ROOT_ENV: &str = "DCC_ARTWORK_ROOT";
pub const CONTRACT_PATH_ENV: &str = "DCC_BUDDY_CURSOR_CONTRACT";
pub const PROFILE_ENV: &str = "DCC_BUDDY_CURSOR_PROFILE";

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

const REQUIRED_RUNTIME_ACTIONS: &[&str] = &[
    "idle", "observe", "click", "drag", "scroll", "text", "key", "navigate", "app", "transfer",
    "record", "system",
];

const REQUIRED_PRESENTATION_OVERRIDES: &[&str] = &["waiting", "done", "failed", "takeover"];

#[derive(Debug, Clone, Deserialize)]
pub struct CursorContract {
    pub schema_version: u32,
    pub version: String,
    pub logical_size: u32,
    pub logical_anchor: [u32; 2],
    #[serde(default)]
    pub native_cursor_sizes: Vec<u32>,
    pub shared_assets: SharedAssets,
    pub state_contract: StateContract,
    pub roles: BTreeMap<String, RoleEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SharedAssets {
    pub takeover: AssetRef,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssetRef {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StateContract {
    pub runtime_actions: Vec<String>,
    pub presentation_overrides: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RoleEntry {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub accent: Option<String>,
    #[serde(default)]
    pub slots: BTreeMap<String, AssetRef>,
    #[serde(default)]
    pub sources: BTreeMap<String, AssetRef>,
    pub states: BTreeMap<String, String>,
}

impl RoleEntry {
    /// Returns the role's asset map (`slots` for `studio_profile`, `sources` for `portrait_variant`).
    pub fn asset_map(&self) -> &BTreeMap<String, AssetRef> {
        if !self.sources.is_empty() {
            &self.sources
        } else {
            &self.slots
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedCursorState {
    pub profile: String,
    pub state: String,
    pub slot: String,
    pub asset_path: String,
    pub sha256: String,
    pub logical_size: u32,
    pub logical_anchor: [u32; 2],
    pub hide_portrait: bool,
    pub preserve_native_cursor: bool,
    pub click_pose_ms: Option<u64>,
}

/// Loaded, validated cursor registry backed by an external Artwork root directory.
#[derive(Debug, Clone)]
pub struct CursorRegistry {
    artwork_root: PathBuf,
    contract: CursorContract,
    contract_sha256: String,
}

impl CursorRegistry {
    /// Load and validate `contract.json` from an Artwork root containing
    /// `studio/cursors/contract.json`.
    pub fn load_from_artwork_root(artwork_root: impl Into<PathBuf>) -> Result<Self> {
        let root = artwork_root.into();
        let contract_path = root.join("studio").join("cursors").join("contract.json");
        Self::load_from_paths(root, contract_path)
    }

    /// Load and validate a contract file with assets resolved relative to `artwork_root`.
    pub fn load_from_paths(
        artwork_root: impl Into<PathBuf>,
        contract_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        let artwork_root = artwork_root.into();
        let contract_path = contract_path.into();
        let bytes = fs::read(&contract_path)
            .with_context(|| format!("read cursor contract: {}", contract_path.display()))?;
        let contract_sha256 = sha256_hex(&bytes);
        let contract: CursorContract =
            serde_json::from_slice(&bytes).context("parse cursor contract JSON")?;
        validate_contract(&contract)?;
        Ok(Self {
            artwork_root,
            contract,
            contract_sha256,
        })
    }

    /// Attempt to load from environment variables (`DCC_BUDDY_CURSOR_CONTRACT`,
    /// then `DCC_ARTWORK_ROOT`). Returns `None` when not configured or invalid
    /// so the HUD safely falls back to the default pointer presentation.
    pub fn load_from_env() -> Option<Self> {
        if let Ok(contract_raw) = std::env::var(CONTRACT_PATH_ENV) {
            let trimmed = contract_raw.trim();
            if !trimmed.is_empty() {
                let contract_path = PathBuf::from(trimmed);
                let artwork_root = std::env::var(ARTWORK_ROOT_ENV)
                    .ok()
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| infer_artwork_root(&contract_path))?;
                return Self::load_from_paths(artwork_root, contract_path).ok();
            }
        }
        if let Ok(root_raw) = std::env::var(ARTWORK_ROOT_ENV) {
            let trimmed = root_raw.trim();
            if !trimmed.is_empty() {
                return Self::load_from_artwork_root(trimmed).ok();
            }
        }
        None
    }

    pub fn contract(&self) -> &CursorContract {
        &self.contract
    }

    pub fn contract_sha256(&self) -> &str {
        &self.contract_sha256
    }

    /// Dynamically lists every registered profile key in the contract.
    pub fn profile_keys(&self) -> Vec<&str> {
        self.contract.roles.keys().map(String::as_str).collect()
    }

    /// Resolve a profile key and logical state without loading asset bytes.
    pub fn resolve_state(
        &self,
        profile_key: &str,
        logical_state: &str,
    ) -> Option<ResolvedCursorState> {
        let role = self.contract.roles.get(profile_key)?;
        let slot = role.states.get(logical_state)?;

        if logical_state == "takeover" || slot == "takeover" {
            let takeover = &self.contract.shared_assets.takeover;
            return Some(ResolvedCursorState {
                profile: profile_key.to_owned(),
                state: logical_state.to_owned(),
                slot: "takeover".to_owned(),
                asset_path: takeover.path.clone(),
                sha256: takeover.sha256.clone(),
                logical_size: self.contract.logical_size,
                logical_anchor: self.contract.logical_anchor,
                hide_portrait: true,
                preserve_native_cursor: true,
                click_pose_ms: None,
            });
        }

        let asset = role.asset_map().get(slot)?;
        Some(ResolvedCursorState {
            profile: profile_key.to_owned(),
            state: logical_state.to_owned(),
            slot: slot.clone(),
            asset_path: asset.path.clone(),
            sha256: asset.sha256.clone(),
            logical_size: self.contract.logical_size,
            logical_anchor: self.contract.logical_anchor,
            hide_portrait: false,
            preserve_native_cursor: false,
            click_pose_ms: (logical_state == "click").then_some(CLICK_POSE_DURATION_MS),
        })
    }

    /// Read and strictly verify a referenced PNG asset from the Artwork root.
    pub fn load_verified_png(&self, asset: &AssetRef) -> Result<Vec<u8>> {
        let rel = sanitize_relative_path(&asset.path)?;
        let full_path = self.artwork_root.join(rel);
        let bytes = fs::read(&full_path)
            .with_context(|| format!("read cursor asset: {}", full_path.display()))?;
        ensure!(
            bytes.starts_with(&PNG_MAGIC),
            "cursor asset is not a valid PNG: {}",
            asset.path
        );
        let actual_sha = sha256_hex(&bytes);
        ensure!(
            actual_sha.eq_ignore_ascii_case(&asset.sha256),
            "cursor asset SHA-256 mismatch for {}: expected {}, got {}",
            asset.path,
            asset.sha256,
            actual_sha
        );
        Ok(bytes)
    }

    /// Build a compact JSON payload for `overlay.html` containing only the
    /// active profile's deduplicated verified PNG assets plus the shared
    /// arrow-only `takeover` asset. Returns `None` on any validation error so
    /// the caller falls back safely to the native/reticle pointer.
    pub fn build_overlay_payload(&self, requested_profile: Option<&str>) -> Option<Value> {
        let profile_key = requested_profile
            .filter(|k| self.contract.roles.contains_key(*k))
            .or_else(|| {
                self.contract
                    .roles
                    .contains_key("classic")
                    .then_some("classic")
            })
            .or_else(|| self.contract.roles.keys().next().map(String::as_str))?;
        let role = self.contract.roles.get(profile_key)?;

        let takeover_bytes = self
            .load_verified_png(&self.contract.shared_assets.takeover)
            .ok()?;
        let takeover_data_url = png_data_url(&takeover_bytes);

        let mut assets = serde_json::Map::new();
        for (slot, asset_ref) in role.asset_map() {
            let bytes = self.load_verified_png(asset_ref).ok()?;
            assets.insert(slot.clone(), Value::String(png_data_url(&bytes)));
        }
        assets.insert("takeover".to_owned(), Value::String(takeover_data_url));

        let states: serde_json::Map<String, Value> = role
            .states
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();

        let is_pinned_contract = self
            .contract_sha256
            .eq_ignore_ascii_case(ARTWORK_CONTRACT_SHA256);
        let artwork_commit = is_pinned_contract.then_some(ARTWORK_COMMIT);
        let source_pack_sha256 = is_pinned_contract.then_some(ARTWORK_SOURCE_PACK_SHA256);

        Some(json!({
            "schemaVersion": self.contract.schema_version,
            "contractVersion": self.contract.version,
            "contractSha256": self.contract_sha256,
            "artworkCommit": artwork_commit,
            "sourcePackSha256": source_pack_sha256,
            "logicalSize": self.contract.logical_size,
            "logicalAnchor": self.contract.logical_anchor,
            "clickPoseMs": CLICK_POSE_DURATION_MS,
            "profile": {
                "key": profile_key,
                "id": role.id,
                "name": role.name,
                "kind": role.kind,
                "variant": role.variant,
                "accent": role.accent,
            },
            "profiles": self.profile_keys(),
            "states": states,
            "assets": assets,
        }))
    }
}

/// Produce the serialized JSON expression injected into `overlay.html`.
/// Returns `"null"` whenever no valid external contract is configured, so the
/// overlay remains on its safe fallback pointer without error.
pub fn initial_overlay_payload_json() -> String {
    let requested = std::env::var(PROFILE_ENV).ok();
    CursorRegistry::load_from_env()
        .and_then(|registry| registry.build_overlay_payload(requested.as_deref()))
        .and_then(|value| serde_json::to_string(&value).ok())
        .map(|json| json.replace('<', "\\u003c"))
        .unwrap_or_else(|| "null".to_owned())
}

/// Assemble the inline overlay HTML and fail closed to `"null"` when the
/// rendered document exceeds `MAX_OVERLAY_HTML_BYTES` (protecting Windows
/// WebView2 `NavigateToString` from failing startup on oversized skins).
pub fn assemble_overlay_html(
    template: &str,
    tokens: &str,
    i18n: &str,
    cursor_skin: &str,
) -> String {
    let base = template
        .replace("__TOKENS__", tokens)
        .replace("__I18N__", i18n);
    let candidate = base.replace("__CURSOR_SKIN__", cursor_skin);
    if candidate.len() <= MAX_OVERLAY_HTML_BYTES {
        candidate
    } else {
        base.replace("__CURSOR_SKIN__", "null")
    }
}

/// Map a SkyDive overlay phase and optional action name to a contract state.
/// Completion (`done`) and warning (`failed`) are emitted only for explicit
/// confirmed phases.
pub fn map_overlay_phase_to_cursor_state(phase: &str, action: Option<&str>) -> &'static str {
    if phase == "takeover" {
        return "takeover";
    }
    if phase == "done" || phase == "step_done" {
        return "done";
    }
    if phase == "error" || phase == "failed" {
        return "failed";
    }
    if phase == "preview" || phase == "waiting" {
        return "waiting";
    }
    if phase == "thinking" || phase == "observe" {
        return "observe";
    }
    if phase == "idle" {
        return "idle";
    }
    if let Some(raw_action) = action {
        match raw_action.trim().to_ascii_lowercase().as_str() {
            "idle" => "idle",
            "observe" | "look" => "observe",
            "click" | "double_click" | "right_click" => "click",
            "drag" => "drag",
            "scroll" => "scroll",
            "text" | "type" => "text",
            "key" | "hotkey" => "key",
            "navigate" => "navigate",
            "app" | "launch" => "app",
            "transfer" => "transfer",
            "record" => "record",
            "system" => "system",
            _ => "app",
        }
    } else if phase == "acting" {
        "app"
    } else {
        "observe"
    }
}

fn validate_contract(contract: &CursorContract) -> Result<()> {
    ensure!(
        contract.schema_version == REQUIRED_SCHEMA_VERSION,
        "unsupported cursor contract schema_version: {}",
        contract.schema_version
    );
    ensure!(
        contract.logical_size == REQUIRED_LOGICAL_SIZE,
        "unexpected cursor logical_size: {} (expected {})",
        contract.logical_size,
        REQUIRED_LOGICAL_SIZE
    );
    ensure!(
        contract.logical_anchor == REQUIRED_LOGICAL_ANCHOR,
        "unexpected cursor logical_anchor: {:?} (expected {:?})",
        contract.logical_anchor,
        REQUIRED_LOGICAL_ANCHOR
    );
    sanitize_relative_path(&contract.shared_assets.takeover.path)?;
    ensure!(
        is_sha256_hex(&contract.shared_assets.takeover.sha256),
        "invalid takeover SHA-256"
    );
    for required in REQUIRED_RUNTIME_ACTIONS {
        ensure!(
            contract
                .state_contract
                .runtime_actions
                .iter()
                .any(|s| s == required),
            "missing required runtime action in contract: {required}"
        );
    }
    for required in REQUIRED_PRESENTATION_OVERRIDES {
        ensure!(
            contract
                .state_contract
                .presentation_overrides
                .iter()
                .any(|s| s == required),
            "missing required presentation override in contract: {required}"
        );
    }
    ensure!(
        !contract.roles.is_empty(),
        "cursor contract defines zero roles"
    );

    for (role_key, role) in &contract.roles {
        let asset_map = role.asset_map();
        ensure!(
            !asset_map.is_empty(),
            "cursor role '{role_key}' defines no asset slots or sources"
        );
        for (slot, asset) in asset_map {
            sanitize_relative_path(&asset.path)?;
            ensure!(
                is_sha256_hex(&asset.sha256),
                "cursor role '{role_key}' slot '{slot}' has invalid SHA-256"
            );
        }
        for state in REQUIRED_RUNTIME_ACTIONS
            .iter()
            .chain(REQUIRED_PRESENTATION_OVERRIDES.iter())
        {
            let target_slot = role.states.get(*state).with_context(|| {
                format!("cursor role '{role_key}' missing state mapping '{state}'")
            })?;
            if *state == "takeover" {
                ensure!(
                    target_slot == "takeover",
                    "cursor role '{role_key}' must map 'takeover' to shared 'takeover' asset"
                );
            } else {
                ensure!(
                    target_slot == "takeover" || asset_map.contains_key(target_slot),
                    "cursor role '{role_key}' state '{state}' references unknown slot '{target_slot}'"
                );
            }
        }
    }
    Ok(())
}

fn sanitize_relative_path(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() || raw.contains('\\') || raw.contains('\0') {
        bail!("invalid cursor asset path: {raw}");
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        bail!("cursor asset path must be relative: {raw}");
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => bail!("cursor asset path escapes root: {raw}"),
        }
    }
    ensure!(!clean.as_os_str().is_empty(), "empty cursor asset path");
    Ok(clean)
}

fn infer_artwork_root(contract_path: &Path) -> Option<PathBuf> {
    // Expected layout: <root>/studio/cursors/contract.json
    contract_path
        .parent()?
        .parent()?
        .parent()
        .map(Path::to_path_buf)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn is_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

fn png_data_url(bytes: &[u8]) -> String {
    format!("data:image/png;base64,{}", STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn minimal_png() -> Vec<u8> {
        let mut bytes = PNG_MAGIC.to_vec();
        bytes.extend_from_slice(&[0u8; 16]);
        bytes
    }

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("skydive-cursor-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_asset(root: &Path, rel: &str, bytes: &[u8]) -> String {
        let full = root.join(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, bytes).unwrap();
        sha256_hex(bytes)
    }

    fn write_sample_contract(root: &Path, extra_role: bool, anchor: [u32; 2]) -> PathBuf {
        let png = minimal_png();
        let takeover_sha = write_asset(root, "studio/cursors/variants/shared/takeover.png", &png);
        let idle_sha = write_asset(root, "studio/pets/classic/idle.png", &png);
        let work_sha = write_asset(root, "studio/pets/classic/work.png", &png);
        let mut roles = serde_json::Map::new();
        roles.insert(
            "classic".to_owned(),
            json!({
                "id": "voxy.l",
                "name": "Classic",
                "kind": "studio_profile",
                "slots": {
                    "idle": { "path": "studio/pets/classic/idle.png", "sha256": idle_sha },
                    "work": { "path": "studio/pets/classic/work.png", "sha256": work_sha }
                },
                "states": {
                    "idle": "idle", "observe": "idle", "click": "work", "drag": "work",
                    "scroll": "idle", "text": "work", "key": "work", "navigate": "idle",
                    "app": "work", "transfer": "work", "record": "work", "system": "work",
                    "waiting": "idle", "done": "idle", "failed": "work", "takeover": "takeover"
                }
            }),
        );
        if extra_role {
            let fut_sha = write_asset(root, "studio/cursors/variants/future/idle.png", &png);
            roles.insert(
                "future-custom".to_owned(),
                json!({
                    "id": "voxy.future",
                    "name": "Future",
                    "kind": "portrait_variant",
                    "variant": "portrait",
                    "sources": {
                        "idle": { "path": "studio/cursors/variants/future/idle.png", "sha256": fut_sha }
                    },
                    "states": {
                        "idle": "idle", "observe": "idle", "click": "idle", "drag": "idle",
                        "scroll": "idle", "text": "idle", "key": "idle", "navigate": "idle",
                        "app": "idle", "transfer": "idle", "record": "idle", "system": "idle",
                        "waiting": "idle", "done": "idle", "failed": "idle", "takeover": "takeover"
                    }
                }),
            );
        }
        let doc = json!({
            "schema_version": 1,
            "version": "0.1.0",
            "logical_size": 32,
            "logical_anchor": anchor,
            "native_cursor_sizes": [24, 32, 48, 64, 96, 128],
            "shared_assets": {
                "takeover": {
                    "path": "studio/cursors/variants/shared/takeover.png",
                    "sha256": takeover_sha
                }
            },
            "state_contract": {
                "runtime_actions": REQUIRED_RUNTIME_ACTIONS,
                "presentation_overrides": REQUIRED_PRESENTATION_OVERRIDES
            },
            "roles": roles
        });
        let contract_path = root.join("studio/cursors/contract.json");
        fs::create_dir_all(contract_path.parent().unwrap()).unwrap();
        fs::write(&contract_path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        contract_path
    }

    #[test]
    fn loads_dynamic_profiles_and_preserves_hotspot_and_takeover() {
        let root = temp_root("valid");
        write_sample_contract(&root, true, [4, 4]);
        let registry = CursorRegistry::load_from_artwork_root(&root).unwrap();

        assert_eq!(registry.profile_keys(), vec!["classic", "future-custom"]);

        let click = registry.resolve_state("classic", "click").unwrap();
        assert_eq!(click.logical_size, 32);
        assert_eq!(click.logical_anchor, [4, 4]);
        assert!(!click.hide_portrait);
        assert!(!click.preserve_native_cursor);
        assert_eq!(click.click_pose_ms, Some(150));

        let takeover = registry.resolve_state("future-custom", "takeover").unwrap();
        assert!(takeover.hide_portrait);
        assert!(takeover.preserve_native_cursor);
        assert_eq!(takeover.slot, "takeover");
        assert_eq!(takeover.logical_anchor, [4, 4]);

        let payload = registry
            .build_overlay_payload(Some("future-custom"))
            .unwrap();
        assert_eq!(payload["profile"]["key"], "future-custom");
        assert_eq!(payload["logicalAnchor"], json!([4, 4]));
        assert_eq!(payload["clickPoseMs"], 150);
        // Sample contract digest differs from ARTWORK_CONTRACT_SHA256, so pinned
        // upstream provenance fields must remain null.
        assert!(payload["artworkCommit"].is_null());
        assert!(payload["sourcePackSha256"].is_null());
        assert!(
            payload["assets"]["takeover"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn falls_back_to_null_when_overlay_html_exceeds_webview_limit() {
        let template = "<style>__TOKENS__</style><script>__I18N__</script><script>window.__BUDDY_CURSOR_SKIN__=__CURSOR_SKIN__;</script>";
        let small = assemble_overlay_html(template, "", "", "{\"ok\":true}");
        assert!(small.contains("window.__BUDDY_CURSOR_SKIN__={\"ok\":true};"));

        let huge_payload = format!("\"{}\"", "a".repeat(MAX_OVERLAY_HTML_BYTES));
        let fallback = assemble_overlay_html(template, "", "", &huge_payload);
        assert!(fallback.contains("window.__BUDDY_CURSOR_SKIN__=null;"));
        assert!(fallback.len() <= MAX_OVERLAY_HTML_BYTES);
    }

    #[test]
    fn rejects_wrong_hotspot_and_path_traversal() {
        let bad_anchor = temp_root("bad-anchor");
        write_sample_contract(&bad_anchor, false, [0, 0]);
        let err = CursorRegistry::load_from_artwork_root(&bad_anchor)
            .unwrap_err()
            .to_string();
        assert!(err.contains("logical_anchor"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(bad_anchor);

        assert!(sanitize_relative_path("../escape.png").is_err());
        assert!(sanitize_relative_path("studio/../escape.png").is_err());
        assert!(sanitize_relative_path("C:\\Windows\\x.png").is_err());
        assert!(sanitize_relative_path("/etc/passwd").is_err());
    }

    #[test]
    fn fails_closed_on_sha256_mismatch_or_non_png_bytes() {
        let root = temp_root("bad-hash");
        write_sample_contract(&root, false, [4, 4]);
        let registry = CursorRegistry::load_from_artwork_root(&root).unwrap();

        let target = root.join("studio/pets/classic/idle.png");
        fs::write(&target, b"corrupted-not-a-png").unwrap();
        assert!(registry.build_overlay_payload(Some("classic")).is_none());

        let err = registry
            .load_verified_png(&registry.contract().roles["classic"].slots["idle"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a valid PNG"), "unexpected error: {err}");

        let mut spoofed_png = minimal_png();
        spoofed_png.push(42);
        fs::write(&target, spoofed_png).unwrap();
        let err = registry
            .load_verified_png(&registry.contract().roles["classic"].slots["idle"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("SHA-256 mismatch"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn maps_overlay_phases_without_faking_done_or_failed() {
        assert_eq!(
            map_overlay_phase_to_cursor_state("thinking", None),
            "observe"
        );
        assert_eq!(
            map_overlay_phase_to_cursor_state("preview", None),
            "waiting"
        );
        assert_eq!(
            map_overlay_phase_to_cursor_state("acting", Some("drag")),
            "drag"
        );
        assert_eq!(
            map_overlay_phase_to_cursor_state("acting", Some("click")),
            "click"
        );
        assert_eq!(map_overlay_phase_to_cursor_state("acting", None), "app");
        assert_eq!(map_overlay_phase_to_cursor_state("step_done", None), "done");
        assert_eq!(map_overlay_phase_to_cursor_state("done", None), "done");
        assert_eq!(map_overlay_phase_to_cursor_state("error", None), "failed");
        assert_eq!(
            map_overlay_phase_to_cursor_state("takeover", Some("drag")),
            "takeover"
        );
    }
}
