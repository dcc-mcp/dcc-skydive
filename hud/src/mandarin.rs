//! A narrow local grammar for explicit Chinese form edits. It selects no
//! handles, cannot click or launch, and produces the same reviewable steps as
//! the model. If any clause is uncertain the entire request goes to planning.
use crate::intent::{Action, Intent, normalize};
use std::collections::HashSet;

fn strip<'a>(s: &'a str, words: &[&str]) -> Option<&'a str> {
    words.iter().find_map(|w| s.strip_prefix(w).map(str::trim))
}

fn safe_label(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 48
        && s.chars().all(|c| c.is_alphanumeric() || " -_".contains(c))
        && ![
            "不要",
            "不用",
            "能否",
            "不是",
            "是否",
            "不要再",
            "或者",
            "但是",
            "并且",
            "全部",
            "所有",
            "别",
            "如果",
            "已经",
            "直接",
            "取消",
            "同时",
            "如何",
            "怎么",
            "顺便",
            "再把",
            "除了",
            "任意",
        ]
        .iter()
        .any(|q| s.contains(q))
}
fn split_app(s: &str) -> Option<(&str, &str)> {
    let request = strip(s, &["请帮我", "请你", "麻烦帮我", "麻烦你", "帮我", "请"]).unwrap_or(s);
    let rest = request.strip_prefix('在')?;
    for sep in ["里面", "里", "中"] {
        if let Some((app, edits)) = rest.rsplit_once(sep) {
            let app = app.trim();
            if safe_label(app) && !app.contains(['把', '将']) && app.chars().count() >= 2 {
                return Some((app, edits.trim().trim_start_matches(['，', ',']).trim()));
            }
        }
    }
    None
}
fn edit(s: &str) -> Option<Action> {
    let s = s.trim();
    if let Some(field) = strip(
        s,
        &["打开", "勾选", "开启", "启用", "取消勾选", "关闭", "禁用"],
    ) {
        let name = field.strip_suffix("复选框").unwrap_or(field).trim();
        return safe_label(name).then(|| {
            Action::Check(
                name.into(),
                strip(s, &["取消勾选", "关闭", "禁用"]).is_none(),
            )
        });
    }
    let rest = strip(s, &["把", "将"])?;
    let (key, value) = [
        "填写为",
        "设置为",
        "填成",
        "填为",
        "改成",
        "改为",
        "设为",
        "写成",
        "写为",
        "输入为",
    ]
    .iter()
    .find_map(|word| rest.split_once(word))?;
    let (key, value) = (key.trim(), value.trim());
    if !safe_label(key)
        || value.is_empty()
        || value.chars().count() > 128
        || value.contains(['，', ',', '、', '；', ';'])
        || [
            "还有",
            "并且",
            "同时",
            "顺便",
            "接着",
            "再把",
            "再将",
            "并打开",
            "再打开",
            "不要",
            "别再",
            "改成",
            "设为",
        ]
        .iter()
        .any(|q| value.contains(q))
    {
        return None;
    }
    Some(Action::Fill(key.into(), value.into()))
}
pub fn controls(raw: &str) -> Option<(String, Intent, String)> {
    let raw = raw.trim().trim_end_matches(['。', '！', '!']);
    if raw.len() > 1024
        || raw.chars().any(char::is_control)
        || raw.contains(['?', '？'])
        || raw.ends_with(['吗', '么', '吧'])
    {
        return None;
    }
    let (app, body) =
        split_app(raw).or_else(|| raw.starts_with(['把', '将']).then_some(("", raw)))?;
    if ["powerpoint", "ppt", "幻灯片", "blender", "演示文稿"].contains(&normalize(app).as_str())
    {
        return None;
    }
    let mut labels = HashSet::new();
    let mut actions = Vec::new();
    let mut captions = Vec::new();
    for part in body.split("然后") {
        let action = edit(part.trim().trim_end_matches(['，', ',']))?;
        if !labels.insert(normalize(action.label()?)) {
            return None;
        }
        captions.push(match &action {
            Action::Fill(k, v) => format!("填写「{k}」为「{v}」"),
            Action::Check(k, true) => format!("勾选「{k}」"),
            Action::Check(k, false) => format!("取消勾选「{k}」"),
            _ => return None,
        });
        actions.push(action)
    }
    let action = match actions.len() {
        1 if matches!(actions[0], Action::Fill(..)) => actions.remove(0),
        2..=8 => Action::Batch(actions),
        _ => return None,
    };
    Some((app.to_owned(), Intent::Act(action), captions.join(" → ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forms_use_exact_names_literals_and_desired_state() {
        let (app, intent, _) = controls("帮我在语音测试画布里把标题填成蓝天然后打开网格").unwrap();
        assert_eq!(app, "语音测试画布");
        assert_eq!(
            intent,
            Intent::Act(Action::Batch(vec![
                Action::Fill("标题".into(), "蓝天".into()),
                Action::Check("网格".into(), true)
            ]))
        );
        assert_eq!(
            controls("请在图层管理器中将名称设置为 Blue Sky，然后取消勾选可见。")
                .unwrap()
                .1,
            Intent::Act(Action::Batch(vec![
                Action::Fill("名称".into(), "Blue Sky".into()),
                Action::Check("可见".into(), false)
            ]))
        );
    }
    #[test]
    fn decline_instead_of_dropping_a_clause() {
        for text in [
            "不要在画布里把标题填成蓝天然后打开网格",
            "在画布里把标题改成蓝天然后发送",
            "在画布里把标题改成蓝天然后删除内容",
            "在画布里把标题改成蓝天然后关闭网格吗",
            "在画布里把标题改成蓝天然后关闭标题",
            "在画布里把标题改成蓝天，顺便打开网格",
            "请在 PowerPoint 中把标题改成微软雅黑",
            "在画布里打开网格",
        ] {
            assert!(controls(text).is_none(), "{text}")
        }
    }
}
