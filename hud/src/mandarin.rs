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
            "不要",   // i18n-allow
            "不用",   // i18n-allow
            "能否",   // i18n-allow
            "不是",   // i18n-allow
            "是否",   // i18n-allow
            "不要再", // i18n-allow
            "或者",   // i18n-allow
            "但是",   // i18n-allow
            "并且",   // i18n-allow
            "全部",   // i18n-allow
            "所有",   // i18n-allow
            "别",     // i18n-allow
            "如果",   // i18n-allow
            "已经",   // i18n-allow
            "直接",   // i18n-allow
            "取消",   // i18n-allow
            "同时",   // i18n-allow
            "如何",   // i18n-allow
            "怎么",   // i18n-allow
            "顺便",   // i18n-allow
            "再把",   // i18n-allow
            "除了",   // i18n-allow
            "任意",   // i18n-allow
        ]
        .iter()
        .any(|q| s.contains(q))
}
fn split_app(s: &str) -> Option<(&str, &str)> {
    let request = strip(s, &["请帮我", "请你", "麻烦帮我", "麻烦你", "帮我", "请"]).unwrap_or(s); // i18n-allow
    let rest = request.strip_prefix('在')?; // i18n-allow
    let seps = ["里面", "里", "中"]; // i18n-allow
    for sep in seps {
        if let Some((app, edits)) = rest.rsplit_once(sep) {
            let app = app.trim();
            let valid = safe_label(app) && !app.contains(['把', '将']) && app.chars().count() >= 2; // i18n-allow
            if valid {
                return Some((app, edits.trim().trim_start_matches(['，', ',']).trim())); // i18n-allow
            }
        }
    }
    None
}
fn edit(s: &str) -> Option<Action> {
    let s = s.trim();
    if let Some(field) = strip(
        s,
        &["打开", "勾选", "开启", "启用", "取消勾选", "关闭", "禁用"], // i18n-allow
    ) {
        let name = field.strip_suffix("复选框").unwrap_or(field).trim(); // i18n-allow
        return safe_label(name).then(|| {
            Action::Check(
                name.into(),
                strip(s, &["取消勾选", "关闭", "禁用"]).is_none(), // i18n-allow
            )
        });
    }
    let rest = strip(s, &["把", "将"])?; // i18n-allow
    let (key, value) = [
        "填写为", // i18n-allow
        "设置为", // i18n-allow
        "填成",   // i18n-allow
        "填为",   // i18n-allow
        "改成",   // i18n-allow
        "改为",   // i18n-allow
        "设为",   // i18n-allow
        "写成",   // i18n-allow
        "写为",   // i18n-allow
        "输入为", // i18n-allow
    ]
    .iter()
    .find_map(|word| rest.split_once(word))?;
    let (key, value) = (key.trim(), value.trim());
    if !safe_label(key)
        || value.is_empty()
        || value.chars().count() > 128
        || value.contains(['，', ',', '、', '；', ';']) // i18n-allow
        || [
            "还有", // i18n-allow
            "并且", // i18n-allow
            "同时", // i18n-allow
            "顺便", // i18n-allow
            "接着", // i18n-allow
            "再把", // i18n-allow
            "再将", // i18n-allow
            "并打开", // i18n-allow
            "再打开", // i18n-allow
            "不要", // i18n-allow
            "别再", // i18n-allow
            "改成", // i18n-allow
            "设为", // i18n-allow
        ]
        .iter()
        .any(|q| value.contains(q))
    {
        return None;
    }
    Some(Action::Fill(key.into(), value.into()))
}
pub fn controls(raw: &str) -> Option<(String, Intent, String)> {
    let raw = raw.trim().trim_end_matches(['。', '！', '!']); // i18n-allow
    let ends_particle = raw.ends_with(['吗', '么', '吧']); // i18n-allow
    if raw.len() > 1024
        || raw.chars().any(char::is_control)
        || raw.contains(['?', '？']) // i18n-allow
        || ends_particle
    {
        return None;
    }
    let polite = strip(raw, &["请帮我", "请你", "麻烦帮我", "麻烦你", "帮我", "请"]).unwrap_or(raw); // i18n-allow
    let (app, body) = split_app(raw).or_else(|| {
        (polite.starts_with(['把', '将']) // i18n-allow
            || polite.starts_with("勾选") // i18n-allow
            || polite.starts_with("取消勾选")) // i18n-allow
        .then_some(("", polite))
    })?;
    let excluded = ["powerpoint", "ppt", "幻灯片", "blender", "演示文稿"]; // i18n-allow
    if excluded.contains(&normalize(app).as_str()) {
        return None;
    }
    let mut labels = HashSet::new();
    let mut actions = Vec::new();
    let mut captions = Vec::new();
    let mut single_explicit_checkbox = false;
    let parts = body.split("然后"); // i18n-allow
    for part in parts {
        let clause = part.trim().trim_end_matches(['，', ',']); // i18n-allow
        let action = edit(clause)?;
        let is_checkbox = clause.starts_with("勾选") || clause.starts_with("取消勾选"); // i18n-allow
        if actions.is_empty() && is_checkbox {
            single_explicit_checkbox = true;
        }
        if !labels.insert(normalize(action.label()?)) {
            return None;
        }
        captions.push(match &action {
            Action::Fill(k, v) => tr!("app.mandarin.fill", field = k, value = v),
            Action::Check(k, true) => tr!("app.mandarin.check", field = k),
            Action::Check(k, false) => tr!("app.mandarin.uncheck", field = k),
            _ => return None,
        });
        actions.push(action)
    }
    let action = match actions.len() {
        1 if matches!(actions[0], Action::Fill(..))
            || (single_explicit_checkbox && matches!(actions[0], Action::Check(..))) =>
        {
            actions.remove(0)
        }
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
        // Polite-prefixed implicit-window form edits and explicit checkbox controls hit local fast path.
        assert_eq!(
            controls("帮我把标题填成蓝天").unwrap(),
            (
                String::new(),
                Intent::Act(Action::Fill("标题".into(), "蓝天".into())),
                tr!("app.mandarin.fill", field = "标题", value = "蓝天")
            )
        );
        assert_eq!(
            controls("请把名称改为花园，然后关闭阴影。").unwrap().1,
            Intent::Act(Action::Batch(vec![
                Action::Fill("名称".into(), "花园".into()),
                Action::Check("阴影".into(), false)
            ]))
        );
        assert_eq!(
            controls("在设置里取消勾选自动更新").unwrap(),
            (
                "设置".into(),
                Intent::Act(Action::Check("自动更新".into(), false)),
                tr!("app.mandarin.uncheck", field = "自动更新")
            )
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
