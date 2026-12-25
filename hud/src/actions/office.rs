use crate::{cua::Target, session::Fence};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, time::timeout};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Title,
    Slide,
    Selection,
}
impl Scope {
    pub fn label(self) -> String {
        match self {
            Self::Title => tr!("computer.actions_office_scope_title"),
            Self::Slide => tr!("computer.actions_office_scope_slide"),
            Self::Selection => tr!("computer.actions_office_scope_selection"),
        }
    }
}
pub async fn request(
    t: &Target,
    scope: Scope,
    font: &str,
    expected: Option<&str>,
) -> Result<Value> {
    ensure!(
        t.app_name.eq_ignore_ascii_case("powerpnt.exe") && t.class_name == "PPTFrameClass",
        "{}",
        tr!("computer.actions_office_invalid_window")
    );
    let mut data = serde_json::to_vec(
        &json!({"hwnd":t.window_id,"pid":t.pid,"font":font,"scope":scope,"expected":expected,"apply":expected.is_some()}),
    )?;
    data.push(b'\n');
    let path = std::env::current_exe()?.with_file_name("dcc-buddy-powerpoint.exe");
    let mut child = crate::cua::child_process(path)
        .kill_on_drop(true)
        .env_remove("CUEMESH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context(tr!("computer.actions_office_adapter_missing"))?
        .write_all(&data)
        .await?;
    let out = timeout(Duration::from_secs(15), child.wait_with_output())
        .await
        .context(tr!("computer.actions_office_timeout"))??;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    if !out.status.success() || v["ok"] != true {
        bail!(
            "{}",
            match v["error"].as_str().unwrap_or_default() {
                "font_not_installed" => tr!("computer.actions_office_err_font_not_installed"),
                "PowerPoint 0x800401E3" => tr!("computer.actions_office_err_not_ready"),
                "select_text" => tr!("computer.actions_office_err_select_text"),
                "no_title" => tr!("computer.actions_office_err_no_title"),
                "read_only" => tr!("computer.actions_office_err_read_only"),
                "no_text" => tr!("computer.actions_office_err_no_text"),
                _ => tr!("computer.actions_office_err_default"),
            }
        )
    }
    ensure!(
        v["pid"] == t.pid && v["hwnd"] == t.window_id && v["stamp"].is_string(),
        "{}",
        tr!("computer.actions_office_id_mismatch")
    );
    Ok(v)
}
pub async fn apply(
    t: &Target,
    scope: Scope,
    font: &str,
    expected: &Value,
    gate: &Fence,
) -> Result<Value> {
    let start = Instant::now();
    gate.check()?;
    let applied = request(
        t,
        scope,
        font,
        Some(
            expected["stamp"]
                .as_str()
                .context(tr!("computer.actions_office_changed"))?,
        ),
    )
    .await?;
    let dispatch = start.elapsed();
    let check = Instant::now();
    let after = request(t, scope, font, None)
        .await
        .context(tr!("computer.actions_office_readback_failed"))?;
    ensure!(
        after["matched"] == true
            && applied["matched"] == true
            && after["slide"] == expected["slide"]
            && after["count"] == expected["count"],
        "{}",
        tr!("computer.actions_office_font_readback_failed")
    );
    Ok(
        json!({"verified":true,"mutated":true,"message":tr!("computer.actions_office_verified", index = after["index"], count = after["count"], font = font),"dispatch":dispatch.as_millis(),"verify":check.elapsed().as_millis()}),
    )
}
