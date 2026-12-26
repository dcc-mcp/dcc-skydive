//! A new standalone Computer Use call needs a stable, read-only Codex
//! planner, with scheduling tools disabled. A CueMesh Team manifest is
//! a documented consumer setting. No shared manifests or logins change.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const CURRENT_PROFILE_DIR: &str = "voice-planner-v2";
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

    fn create_from_expected(home: &Path, expected: &[u8], legacy: &[u8]) -> Result<Self> {
        ensure!(home.is_absolute(), "语音工作目录无效");
        let workspace = home.join("workspace");
        let run = home.join("run");
        fs::create_dir_all(&workspace)?;
        fs::create_dir_all(&run)?;
        let dir = run.join(CURRENT_PROFILE_DIR);

        // A completed v2 profile is authoritative. This also means an old v1
        // archive cannot become a startup blocker after migration has finished.
        if path_exists(&dir)? {
            validate_profile(&dir, expected)?;
            return Ok(Self { dir });
        }

        // v1 was generated before the bundled app-server path was introduced.
        // Validate it before creating v2 so a user-edited legacy file is never
        // silently bypassed. The legacy directory is read-only from here on.
        let legacy_dir = run.join(LEGACY_PROFILE_DIR);
        if path_exists(&legacy_dir)? {
            ensure!(
                profile_matches(&legacy_dir, legacy)?
                    || profile_matches(&legacy_dir, expected)?,
                "本机语音规划配置已变化，未启动服务"
            );
        }

        create_profile(&dir, expected)?;
        Ok(Self { dir })
    }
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
        assert_eq!(a.dir, home.join("run").join(CURRENT_PROFILE_DIR));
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
                r"C:\Program Files\WindowsApps\OpenAI.Codex_1\app\resources\codex.exe"
                    .into(),
                "app-server".into(),
            ],
        ))
        .unwrap();
        let profile = Profile::create_from_expected(&home, &current, &legacy).unwrap();

        assert_eq!(profile.dir, run.join(CURRENT_PROFILE_DIR));
        assert_eq!(fs::read(legacy_dir.join(PROFILE_FILE)).unwrap(), legacy);
        assert_eq!(
            fs::read(profile.dir.join(PROFILE_FILE)).unwrap(),
            current
        );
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
        assert!(!home.join("run").join(CURRENT_PROFILE_DIR).exists());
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
        assert!(command[0].as_str().unwrap().ends_with("codex") || command[0].as_str().unwrap().ends_with("codex.exe"));
        assert!(entry.get("env").is_none());
    }
}
