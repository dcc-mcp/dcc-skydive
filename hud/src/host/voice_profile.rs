//! A new standalone Computer Use call needs a stable, read-only Codex
//! planner, with scheduling tools disabled. A CueMesh Team manifest is
//! a documented consumer setting. No shared manifests or logins change.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const CURRENT_PROFILE_PREFIX: &str = "voice-planner-v2-";
const FIXED_PROFILE_DIR: &str = "voice-planner-v2";
const LEGACY_PROFILE_DIR: &str = "voice-planner-v1";
const PROFILE_FILE: &str = "cuemesh.yaml";

pub(super) fn eligible(agent: &str, computer: bool, desktop: bool, explicit: bool) -> bool {
    computer && agent == "codex" && !desktop && !explicit
}

pub(super) fn unconfigured(home: &Path) -> bool {
    // Preserve explicitly configured manifests. A read error is not
    // evidence of an empty catalog.
    match fs::read_dir(home.join("manifests")) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

fn document(workspace: &Path) -> Value {
    let mut command = codex_app_server_command();
    command.push("app-server".into());
    document_with_command(workspace, command)
}

fn document_with_command(workspace: &Path, command: Vec<String>) -> Value {
    json!({"apiVersion":"cuemesh.dev/v1","kind":"Team","metadata":{"name":"DCC SkyDive Voice"},
        "agents":[{
            "id":"codex","type":"generic","name":"Codex","provider":"openai",
            "entrypoints":{"acp":{"command":command,
                "protocol":"codex-app-server","automation_tools":false,"cwd":workspace}},
            "capabilities":{"sessions":"supported","acp":"supported"}
        }]
    })
}

fn legacy_document(workspace: &Path) -> Value {
    document_with_command(workspace, vec!["codex".into(), "app-server".into()])
}

/// Prefer the Codex Desktop-bundled App Server when the user has the Desktop
/// app but no standalone CLI on PATH. Desktop's packaged binary speaks the
/// same `codex app-server` protocol. An explicit override remains available
/// for enterprise installs with a custom location.
fn codex_app_server_command() -> Vec<String> {
    if let Some(path) = std::env::var_os("DCC_SKYDIVE_CODEX_APP_SERVER") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return vec![path.to_string_lossy().into_owned()];
        }
    }
    #[cfg(windows)]
    {
        let mut candidates = Vec::new();
        if let Some(root) = std::env::var_os("ProgramFiles") {
            let root = PathBuf::from(root).join("WindowsApps");
            if let Ok(entries) = fs::read_dir(root) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with("OpenAI.Codex_") {
                        let path = entry.path().join("app/resources/codex.exe");
                        if path.is_file() {
                            candidates.push(path);
                        }
                    }
                }
            }
        }
        candidates.sort();
        if let Some(path) = candidates.pop() {
            return vec![path.to_string_lossy().into_owned()];
        }
    }
    vec!["codex".into()]
}

pub(super) struct Profile {
    pub dir: PathBuf,
}
impl Profile {
    pub fn create(home: &Path) -> Result<Self> {
        ensure!(home.is_absolute(), "语音工作目录无效");
        let workspace = home.join("workspace");
        let expected = serde_json::to_vec(&document(&workspace))?;
        let legacy = serde_json::to_vec(&legacy_document(&workspace))?;
        Self::create_from_expected(home, &expected, &legacy)
    }

    fn create_from_expected(home: &Path, expected: &[u8], _legacy: &[u8]) -> Result<Self> {
        ensure!(home.is_absolute(), "语音工作目录无效");
        let workspace = home.join("workspace");
        let run = home.join("run");
        fs::create_dir_all(&workspace)?;
        fs::create_dir_all(&run)?;
        let dir = run.join(format!(
            "{CURRENT_PROFILE_PREFIX}{}",
            profile_fingerprint(expected)
        ));

        // A completed fingerprinted profile is authoritative. A new bundled
        // App Server path creates a new profile and leaves the old one intact.
        if path_exists(&dir)? {
            validate_profile(&dir, expected)?;
            return Ok(Self { dir });
        }

        // Older generated profiles are migration evidence only. A hand-edited
        // file still blocks startup instead of being silently bypassed.
        for name in [FIXED_PROFILE_DIR, LEGACY_PROFILE_DIR] {
            let old_dir = run.join(name);
            if path_exists(&old_dir)? {
                ensure!(
                    profile_is_generated(&old_dir, &workspace)?,
                    "本机语音规划配置已变化，未启动服务"
                );
            }
        }

        create_profile(&dir, expected)?;
        Ok(Self { dir })
    }
}

fn profile_fingerprint(expected: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(expected);
    let full = format!("{:x}", digest.finalize());
    full[..16].to_owned()
}

fn path_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn create_profile(dir: &Path, expected: &[u8]) -> Result<()> {
    // One immutable document per app profile, even after a crash. It
    // contains no prompts, user-selected model or connection secrets.
    if !path_exists(dir)? {
        fs::create_dir(dir)?;
        let path = dir.join(PROFILE_FILE);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(expected)?;
        file.sync_all()?;
    }
    validate_profile(dir, expected)
}

fn profile_matches(dir: &Path, expected: &[u8]) -> Result<bool> {
    let path = dir.join(PROFILE_FILE);
    Ok(fs::symlink_metadata(dir)?.is_dir()
        && fs::read_dir(dir)?.count() == 1
        && fs::symlink_metadata(&path)?.is_file()
        && fs::metadata(&path)?.len() == expected.len() as u64
        && fs::read(path)? == expected)
}

fn profile_is_generated(dir: &Path, workspace: &Path) -> Result<bool> {
    let path = dir.join(PROFILE_FILE);
    if !fs::symlink_metadata(dir)?.is_dir()
        || fs::read_dir(dir)?.count() != 1
        || !fs::symlink_metadata(&path)?.is_file()
    {
        return Ok(false);
    }
    let bytes = fs::read(path)?;
    let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(false);
    };
    let command = doc["agents"][0]["entrypoints"]["acp"]["command"]
        .as_array()
        .filter(|items| items.len() == 2);
    let Some(command) = command else {
        return Ok(false);
    };
    let workspace = workspace.to_string_lossy();
    Ok(doc["apiVersion"].as_str() == Some("cuemesh.dev/v1")
        && doc["kind"].as_str() == Some("Team")
        && doc["metadata"]["name"].as_str() == Some("DCC SkyDive Voice")
        && doc["agents"]
            .as_array()
            .is_some_and(|items| items.len() == 1)
        && doc["agents"][0]["id"].as_str() == Some("codex")
        && doc["agents"][0]["type"].as_str() == Some("generic")
        && doc["agents"][0]["name"].as_str() == Some("Codex")
        && doc["agents"][0]["provider"].as_str() == Some("openai")
        && doc["agents"][0]["entrypoints"]["acp"]["protocol"].as_str() == Some("codex-app-server")
        && doc["agents"][0]["entrypoints"]["acp"]["automation_tools"] == false
        && doc["agents"][0]["entrypoints"]["acp"]["cwd"].as_str() == Some(workspace.as_ref())
        && command[0].as_str().is_some_and(|value| !value.is_empty())
        && command[1].as_str() == Some("app-server")
        && doc["agents"][0]["capabilities"]["sessions"].as_str() == Some("supported")
        && doc["agents"][0]["capabilities"]["acp"].as_str() == Some("supported"))
}

fn validate_profile(dir: &Path, expected: &[u8]) -> Result<()> {
    ensure!(
        profile_matches(dir, expected)?,
        "本机语音规划配置已变化，未启动服务"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_home() -> PathBuf {
        std::env::temp_dir().join(format!(
            "dcc-skydive-profile-{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    fn remove_home(home: &Path) {
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn the_voice_manifest_is_reused_but_never_overwrites_modified_files() {
        let home = temporary_home();
        let a = Profile::create(&home).unwrap();
        assert_eq!(Profile::create(&home).unwrap().dir, a.dir);
        assert!(
            a.dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(CURRENT_PROFILE_PREFIX)
        );
        let path = a.dir.join(PROFILE_FILE);
        fs::write(&path, b"changed").unwrap();
        assert!(Profile::create(&home).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        remove_home(&home);
    }

    #[test]
    fn bundled_app_server_migrates_to_v2_without_touching_v1() {
        let home = temporary_home();
        let workspace = home.join("workspace");
        let run = home.join("run");
        let legacy_dir = run.join(LEGACY_PROFILE_DIR);
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy = serde_json::to_vec(&legacy_document(&workspace)).unwrap();
        fs::write(legacy_dir.join(PROFILE_FILE), &legacy).unwrap();

        let current = serde_json::to_vec(&document_with_command(
            &workspace,
            vec![
                r"C:\Program Files\WindowsApps\OpenAI.Codex_1\app\resources\codex.exe".into(),
                "app-server".into(),
            ],
        ))
        .unwrap();
        let profile = Profile::create_from_expected(&home, &current, &legacy).unwrap();

        assert!(
            profile
                .dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(CURRENT_PROFILE_PREFIX)
        );
        assert_eq!(fs::read(legacy_dir.join(PROFILE_FILE)).unwrap(), legacy);
        assert_eq!(fs::read(profile.dir.join(PROFILE_FILE)).unwrap(), current);
        remove_home(&home);
    }

    #[test]
    fn a_later_desktop_update_gets_a_new_fingerprint_profile() {
        let home = temporary_home();
        let workspace = home.join("workspace");
        let run = home.join("run");
        let fixed_dir = run.join(FIXED_PROFILE_DIR);
        fs::create_dir_all(&fixed_dir).unwrap();
        let old = serde_json::to_vec(&document_with_command(
            &workspace,
            vec!["old-bundled-codex.exe".into(), "app-server".into()],
        ))
        .unwrap();
        fs::write(fixed_dir.join(PROFILE_FILE), &old).unwrap();

        let current = serde_json::to_vec(&document_with_command(
            &workspace,
            vec!["new-bundled-codex.exe".into(), "app-server".into()],
        ))
        .unwrap();
        let legacy = serde_json::to_vec(&legacy_document(&workspace)).unwrap();
        let profile = Profile::create_from_expected(&home, &current, &legacy).unwrap();

        assert_ne!(profile.dir, fixed_dir);
        assert!(
            profile
                .dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(CURRENT_PROFILE_PREFIX)
        );
        assert_eq!(fs::read(fixed_dir.join(PROFILE_FILE)).unwrap(), old);
        assert_eq!(fs::read(profile.dir.join(PROFILE_FILE)).unwrap(), current);
        remove_home(&home);
    }

    #[test]
    fn modified_v1_blocks_migration_without_overwriting_the_file() {
        let home = temporary_home();
        let workspace = home.join("workspace");
        let legacy_dir = home.join("run").join(LEGACY_PROFILE_DIR);
        fs::create_dir_all(&legacy_dir).unwrap();
        let modified = br#"{"modified":true}"#;
        let path = legacy_dir.join(PROFILE_FILE);
        fs::write(&path, modified).unwrap();

        let current = serde_json::to_vec(&document_with_command(
            &workspace,
            vec!["bundled-codex.exe".into(), "app-server".into()],
        ))
        .unwrap();
        let legacy = serde_json::to_vec(&legacy_document(&workspace)).unwrap();
        assert!(Profile::create_from_expected(&home, &current, &legacy).is_err());
        assert_eq!(fs::read(&path).unwrap(), modified);
        assert!(
            !fs::read_dir(home.join("run"))
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(CURRENT_PROFILE_PREFIX))
        );
        remove_home(&home);
    }
    #[test]
    fn scoped_manifest_preserves_native_login_and_other_endpoints() {
        assert!(eligible("codex", true, false, false));
        for (agent, computer, desktop, explicit) in [
            ("codex", false, false, false),
            ("codex", true, true, false),
            ("codex", true, false, true),
            ("claude-code", true, false, false),
            (crate::helium::AGENT, true, false, false),
        ] {
            assert!(!eligible(agent, computer, desktop, explicit));
        }
        let doc = document(Path::new("workspace"));
        let entry = &doc["agents"][0]["entrypoints"]["acp"];
        assert_eq!(entry["automation_tools"], false);
        let command = entry["command"].as_array().unwrap();
        assert_eq!(command.last(), Some(&json!("app-server")));
        assert!(
            command[0].as_str().unwrap().ends_with("codex")
                || command[0].as_str().unwrap().ends_with("codex.exe")
        );
        assert!(entry.get("env").is_none());
    }
}
