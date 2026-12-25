//! A transient menu has its own target. Only a verified launch-scoped
//! export operation can ask for this additional, click-only task.
use super::{Lease, Scope, Target, Turn, cua, parse, running, status, timing};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::sleep;

#[derive(PartialEq, Eq, Debug)]
struct Capture {
    hwnd: u64,
    created: u64,
    thread: u64,
    class: u64,
    bounds: [i32; 4],
}

/// A popup inventory proves neither an input permission nor a general right
/// to follow siblings. Correlate a new capture with this exact editor thread.
fn capture(state: &Value, editor: &Target) -> Result<Option<Capture>> {
    let inventory = &state["native_capture_popup_inventory"];
    let Some(hwnd) = inventory["capture_window_handle"]
        .as_u64()
        .filter(|h| *h != 0)
    else {
        return Ok(None);
    };
    if hwnd == editor.window_id {
        return Ok(None);
    }
    ensure!(
        editor.matches(state)
            && state["foreground"] == true
            && state["exists"] == true
            && inventory["complete"] == true
            && inventory["authorizes_input"] == false
            && inventory.get("refusal_reason") == Some(&Value::Null)
            && inventory["root_window_handle"] == editor.window_id
            && inventory["process_id"] == editor.pid,
        "{}",
        tr!("computer.menu_no_match")
    );
    let entries = inventory["candidates"]
        .as_array()
        .context(tr!("computer.menu_candidate_missing"))?;
    let mut selected = entries.iter().filter(|row| row["window_handle"] == hwnd);
    let item = selected
        .next()
        .context(tr!("computer.menu_capture_unverified"))?;
    ensure!(
        selected.next().is_none()
            && item["visible"] == true
            && item["minimized"] == false
            && item["process_id"] == editor.pid,
        "{}",
        tr!("computer.menu_identity_unique")
    );
    let instance = &item["instance"];
    let root = &state["native_instance"];
    let positive = |key: &str| {
        instance[key]
            .as_u64()
            .filter(|n| *n != 0)
            .context(tr!("computer.menu_instance_missing"))
    };
    let created = positive("process_creation_time_100ns")?;
    let thread = positive("window_thread_id")?;
    ensure!(
        root["process_creation_time_100ns"] == created
            && root["window_thread_id"] == thread
            && (instance["owner_window_handle"] == 0
                || instance["owner_window_handle"] == editor.window_id),
        "{}",
        tr!("computer.menu_other_window")
    );
    let bounds: [i32; 4] = serde_json::from_value(item["visible_bounds"].clone())?;
    ensure!(
        bounds[2] > 0 && bounds[3] > 0,
        "{}",
        tr!("computer.menu_invisible")
    );
    Ok(Some(Capture {
        hwnd,
        created,
        thread,
        class: positive("window_class_hash")?,
        bounds,
    }))
}

fn selected_export(label: &str) -> bool {
    let word = crate::intent::normalize(label.trim_end_matches(['.', '…', ' ']));
    matches!(
        word.as_str(),
        "exportselection"
            | "exportselected"
            | "exportselectedobjects"
            | "导出当前选择" // i18n-allow
            | "导出所选" // i18n-allow
            | "导出所选对象" // i18n-allow
            | "导出选中项" // i18n-allow
            | "匯出所選項目" // i18n-allow
            | "選択項目の書き出し" // i18n-allow
    )
}

fn selector<'a>(tree: &'a Value, menu: &Target, proof: &Capture) -> Result<&'a Value> {
    ensure!(
        menu.window_id == proof.hwnd
            && menu.matches(&tree["target"])
            && tree["observation_id"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
            && tree["accessibility_state_id"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
            && tree["root"]["accessibility_available"] == true
            && tree["root"]["truncated"] == false
            && tree["root"]["degraded"] != true,
        "{}",
        tr!("computer.menu_tree_incomplete")
    );
    let mut choices = tree["root"]["elements"]
        .as_array()
        .context(tr!("computer.menu_missing_items"))?
        .iter()
        .filter(|e| e["role"] == "MenuItem" && e["name"].as_str().is_some_and(selected_export));
    let item = choices
        .next()
        .context(tr!("computer.menu_export_missing"))?;
    ensure!(
        choices.next().is_none()
            && item["process_id"] == menu.pid
            && item["enabled"] == true
            && item["offscreen"] == false
            && item["is_password"] == false
            && item["policy_tier"] == "task_grant"
            && item["invoke_pattern_available"] == true
            && item["bounds_coordinate_mismatch"] == false
            && item["element_identity"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && item["element_token"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
        "{}",
        tr!("computer.menu_no_grant")
    );
    let [x, y, w, h] = proof.bounds.map(f64::from);
    let get = |k: &str| {
        item["bounds"][k]
            .as_f64()
            .context(tr!("computer.menu_bounds_missing"))
    };
    let (left, top, width, height) = (get("x")?, get("y")?, get("width")?, get("height")?);
    ensure!(
        width > 0.
            && height > 0.
            && left >= x
            && top >= y
            && left + width <= x + w
            && top + height <= y + h,
        "{}",
        tr!("computer.menu_too_large")
    );
    Ok(item)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    selected_export: bool,
}

async fn observe(menu: &mut Lease) -> Result<Value> {
    menu.call(
        "accessibility_snapshot",
        json!({"disable_diff":true,"max_depth":12,"max_nodes":256}),
    )
    .await
}

pub(super) async fn after_click(turn: &mut Turn<'_>, editor: &mut Lease) -> Result<bool> {
    let state = editor.call("get_window_state", json!({})).await?;
    let Some(proof) = capture(&state["state"], &editor.target)? else {
        return Ok(false);
    };
    let before = cua::for_process(editor.target.pid).await?;
    let popup = before
        .iter()
        .find(|w| {
            w.window_id == proof.hwnd
                && w.pid == editor.target.pid
                && w.app_name == editor.target.app_name
                && w.class_name.contains("QWindowPopup")
                && (w.owner_window_id.unwrap_or_default() == 0
                    || w.owner_window_id == Some(editor.target.window_id))
                && matches!(
                    crate::intent::normalize(&w.title).as_str(),
                    "file" | "文件" | "檔案" | "ファイル" // i18n-allow
                )
        })
        .context(tr!("computer.menu_other_popup"))?;
    running(turn.mode)?;
    turn.exchange
        .as_mut()
        .context(tr!("computer.menu_missing_transfer"))?
        .bind(popup, turn.mode, turn.emit)
        .await?;
    let mut menu = Lease::start(popup.clone(), Scope::Menu).await?;
    let action=async{
        let initial=observe(&mut menu).await?;
        let proposed=selector(&initial,popup,&proof)?;
        // Share the single permitted label, never recent file names or tokens.
        let prompt=format!("COMPUTER_USE. A native File menu appeared in the authorized source editor. The only available command opens a dialog: {}. Given the full task {} and your previous observations, are ALL and ONLY the requested objects now visibly selected, with the count and placements checked, ready to export? If unsure, return false. Return only {{\"selected_export\":true}} or {{\"selected_export\":false}}. No tool calls.",proposed["name"],serde_json::to_string(&turn.goal)?);
        let answer:Choice=parse(&turn.think(&prompt,None).await?)?;
        ensure!(answer.selected_export,"{}",tr!("computer.menu_no_selection"));
        let fresh=observe(&mut menu).await?;
        let item=selector(&fresh,popup,&proof)?;
        ensure!(fresh["observation_id"].is_string() && fresh["observation_id"]!=initial["observation_id"]
            && item["element_identity"]==proposed["element_identity"] && item["name"]==proposed["name"]
            && item["bounds"]==proposed["bounds"],"{}",tr!("computer.menu_changed"));
        let state=editor.call("get_window_state",json!({})).await?;
        ensure!(capture(&state["state"],&editor.target)?.as_ref()==Some(&proof),"{}",tr!("computer.menu_closed_or_unfocused"));
        running(turn.mode)?;
        ensure!(!turn.updates.merge(&mut turn.goal),"{}",tr!("computer.exchange_goal_changed_no_reuse"));
        status(turn.emit,&tr!("computer.menu_opening_export"));
        timing::mark("menu_dispatch_requested");
        let receipt=menu.call("execute_action",json!({"observation_id":fresh["observation_id"],
            "accessibility_state_id":fresh["accessibility_state_id"],
            "action":{"action":"click","input_kind":"semantic","delivery_mode":"background",
            "element_token":item["element_token"],"intent":"Open the selected-object export dialog in this authorized instance"}})).await;
        timing::mark(if receipt.is_ok_and(|r|r["success"]==true&&r["status"]=="succeeded"){"menu_dispatch_ack"}else{"menu_receipt_uncertain"});
        // Opening a modal window often destroys the transient before its
        // Invoke response arrives. Check for a new owned dialog, never retry.
        for _ in 0..6 {
            running(turn.mode)?;
            let now=cua::for_process(editor.target.pid).await?;
            if dialog_appeared(&editor.target,popup.window_id,&before,&now) {
                timing::mark("menu_dialog_verified");
                return Ok(true)
            }
            sleep(Duration::from_millis(110)).await;
        }
        bail!("{}", tr!("computer.menu_dialog_unverified"))
    }.await;
    menu.stop()
        .await
        .context(tr!("computer.menu_release_failed"))?;
    action
}

fn dialog_appeared(editor: &Target, popup: u64, before: &[Target], current: &[Target]) -> bool {
    if current.iter().any(|t| t.window_id == popup) {
        return false;
    }
    let mut dialogs = current.iter().filter(|t| {
        t.pid == editor.pid
            && t.app_name == editor.app_name
            && t.owner_window_id == Some(editor.window_id)
            && t.is_foreground
            && !t.minimized
            && !before.iter().any(|prior| prior.window_id == t.window_id)
            && ["export", "导出", "匯出", "書き出し"] // i18n-allow
                .iter()
                .any(|key| t.title.to_lowercase().contains(key))
    });
    dialogs.next().is_some() && dialogs.next().is_none()
}

#[cfg(test)]
mod tests;
