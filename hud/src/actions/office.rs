use crate::{cua::Target, session::Fence};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Title,
    Slide,
    Selection,
}
impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "当前页标题",
            Self::Slide => "当前页普通文本框",
            Self::Selection => "选中文字",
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
        "不是有效的演示文稿窗口"
    );
    let mut data = serde_json::to_vec(
        &json!({"hwnd":t.window_id,"pid":t.pid,"font":font,"scope":scope,"expected":expected,"apply":expected.is_some()}),
    )?;
    data.push(b'\n');
    let path = std::env::current_exe()?.with_file_name("dcc-buddy-powerpoint.exe");
    let mut child = Command::new(path)
        .creation_flags(0x08000000)
        .kill_on_drop(true)
        .env_remove("CUEMESH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context("未连接文稿适配器")?
        .write_all(&data)
        .await?;
    let out = timeout(Duration::from_secs(15), child.wait_with_output())
        .await
        .context("文稿服务超时，请核对结果")??;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    if !out.status.success() || v["ok"] != true {
        bail!(
            "{}",
            match v["error"].as_str().unwrap_or_default() {
                "font_not_installed" => "未安装此字体，请换一个字体名",
                "PowerPoint 0x800401E3" => "PowerPoint 未就绪，请检查应用权限或切回文稿后重试",
                "select_text" => "请先选中需要修改的文字",
                "no_title" => "该页没有标题占位符，可指定选中文字或当前页",
                "read_only" => "当前演示文稿只读",
                "no_text" => "此页没有可编辑的普通文本框",
                _ => "演示文稿无响应或内容已变化，请核对当前页",
            }
        )
    }
    ensure!(
        v["pid"] == t.pid && v["hwnd"] == t.window_id && v["stamp"].is_string(),
        "文稿标识不匹配"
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
        Some(expected["stamp"].as_str().context("文稿已改变")?),
    )
    .await?;
    let dispatch = start.elapsed();
    let check = Instant::now();
    let after = request(t, scope, font, None)
        .await
        .context("已修改，文稿回读失败，请人工检查")?;
    ensure!(
        after["matched"] == true
            && applied["matched"] == true
            && after["slide"] == expected["slide"]
            && after["count"] == expected["count"],
        "字体回读未通过，请核对文稿，必要时撤销"
    );
    Ok(
        json!({"verified":true,"message":format!("已核实第 {} 页 {} 处字体为 {font} · 未保存",after["index"],after["count"]),"dispatch":dispatch.as_millis(),"verify":check.elapsed().as_millis()}),
    )
}
