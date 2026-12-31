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
    json!({"apiVersion":"cuemesh.dev/v1","kind":"Team","metadata":{"name":"DCC Buddy Voice"},
        "agents":[{
            "id":"codex","type":"generic","name":"Codex","provider":"openai",
            "entrypoints":{"acp":{"command":[
                    "codex",
                    "app-server",
                    "-c",
                    "notify=[]",
                    "-c",
                    "mcp_servers={}",
                    "-c",
                    "plugins={}",
                    "-c",
                    "project_doc_max_bytes=0"
                ],
                "protocol":"codex-app-server","automation_tools":false,"cwd":workspace}},
            "capabilities":{"sessions":"supported","acp":"supported"}
        }]
    })
}

pub(super) struct Profile {
    pub dir: PathBuf,
}
impl Profile {
    pub fn create(home: &Path) -> Result<Self> {
        ensure!(
            home.is_absolute(),
            "{}",
            tr!("planner.host.voice_home_invalid")
        );
        let workspace = home.join("workspace");
        let run = home.join("run");
        fs::create_dir_all(&workspace)?;
        fs::create_dir_all(&run)?;
        let dir = run.join("voice-planner-v2");
        let path = dir.join("cuemesh.yaml");
        let expected = serde_json::to_vec(&document(&workspace))?;
        // One immutable document per app profile, even after a crash. It
        // contains no prompts, user-selected model or connection secrets.
        if !dir.try_exists()? {
            fs::create_dir(&dir)?;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            file.write_all(&expected)?;
        }
        ensure!(
            fs::symlink_metadata(&dir)?.is_dir()
                && fs::read_dir(&dir)?.count() == 1
                && fs::symlink_metadata(&path)?.is_file()
                && fs::metadata(&path)?.len() == expected.len() as u64
                && fs::read(&path)? == expected,
            "{}",
            tr!("planner.host.voice_profile_changed")
        );
        Ok(Self { dir })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_voice_manifest_is_reused_but_never_overwrites_modified_files() {
        let home = std::env::temp_dir().join(format!(
            "dcc-buddy-profile-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let a = Profile::create(&home).unwrap();
        assert_eq!(Profile::create(&home).unwrap().dir, a.dir);
        let path = a.dir.join("cuemesh.yaml");
        fs::write(&path, b"changed").unwrap();
        assert!(Profile::create(&home).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        fs::remove_file(path).unwrap();
        for dir in [a.dir, home.join("workspace"), home.join("run"), home] {
            fs::remove_dir(dir).unwrap();
        }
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
        assert_eq!(
            entry["command"],
            json!([
                "codex",
                "app-server",
                "-c",
                "notify=[]",
                "-c",
                "mcp_servers={}",
                "-c",
                "plugins={}",
                "-c",
                "project_doc_max_bytes=0"
            ])
        );
        assert!(entry.get("env").is_none());
    }
}
