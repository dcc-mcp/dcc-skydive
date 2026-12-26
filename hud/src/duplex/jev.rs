//! Optional classification of ambiguous window categories. No action or target is returned.
use super::{DuplexKind, Target, TurnDecision};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

const MODEL: &str = "jev-1.16.0";
const ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
const BUDGET: Duration = Duration::from_millis(350);

pub(crate) struct Config {
    key: String,
    endpoint: String,
    #[cfg(test)]
    fresh: Vec<Target>,
}

#[derive(Deserialize)]
struct Response {
    model: String,
    answers: Answers,
}
#[derive(Deserialize)]
struct Answers {
    route: Answer,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Answer {
    Choice { choice: Route, confidence: f64 },
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Route {
    Clarify,
    Delegate,
}

// Only closed vocabulary leaves the device. Never send transcripts, titles or handles.
fn category(text: &str) -> Option<&'static str> {
    let text = text.trim().trim_end_matches(['。', '!', '！']); // i18n-allow
    let noun = ["切到", "切换到", "切换至", "switch to "] // i18n-allow
        .iter()
        .find_map(|p| text.strip_prefix(p))?; // i18n-allow
    match noun {
        "三维建模软件" | "建模软件" | "3D软件" => Some("3D modeling"), // i18n-allow
        "the modeling app" => Some("3D modeling"),
        "浏览器" | "the browser" => Some("web browsing"), // i18n-allow
        "编辑器" | "the editor" => Some("editing"),       // i18n-allow
        _ => None,
    }
}

fn label(w: &Target) -> Option<&'static str> {
    let name = crate::decision::process(&w.app_name);
    crate::computer::KNOWN_APP_ALIASES
        .iter()
        .find_map(|&(_, id)| (name == id).then_some(id))
}

impl Config {
    pub(crate) fn from_env() -> Option<Self> {
        if [
            "DCC_BUDDY_SESSION",
            "CUEMESH_API_URL",
            "CUEMESH_DIR",
            "CUEMESH_TOKEN",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
            || std::env::var("DCC_BUDDY_JEV_CLARIFY").as_deref() != Ok("1")
            || std::env::var("JEV_ENDPOINT").as_deref() != Ok(ENDPOINT)
        {
            return None;
        }
        let key = std::env::var("JEV_API_KEY").ok()?;
        if key.trim().is_empty() {
            return None;
        }
        Some(Self {
            key,
            endpoint: ENDPOINT.into(),
            #[cfg(test)]
            fresh: vec![],
        })
    }

    pub(super) async fn clarify(self, text: &str, windows: &[Target]) -> Option<TurnDecision> {
        let [a, b] = windows else { return None };
        let category = category(text)?;
        if crate::intent::parse(text).is_some() || a.window_id == b.window_id {
            return None;
        }
        let apps = [label(a)?, label(b)?];
        if apps[0] == apps[1] {
            return None;
        }
        let deadline = tokio::time::Instant::now() + BUDGET;
        let result = tokio::time::timeout_at(deadline, self.check(category, apps, windows))
            .await
            .ok()??;
        (tokio::time::Instant::now() < deadline).then_some(result)
    }
    async fn check(
        self,
        category: &str,
        apps: [&str; 2],
        windows: &[Target],
    ) -> Option<TurnDecision> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .ok()?;
        let body = json!({
            "model":MODEL,
            "state":format!("Switch to category {category}. Open applications: {}, {}.", apps[0],apps[1]),
            "questions":{"route":{
                "type":"choice",
                "instructions":"Do both applications clearly match the requested category?",
                "criteria":{"clarify":"Both match, ask which one.","delegate":"One, neither, or uncertain."}
            }}
        });
        let response = client
            .post(&self.endpoint)
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let r: Response = response.json().await.ok()?;
        let Answer::Choice {
            choice: Route::Clarify,
            confidence,
        } = r.answers.route
        else {
            return None;
        };
        if r.model != MODEL || !(0.90..=1.0).contains(&confidence) {
            return None;
        }
        #[cfg(not(test))]
        let fresh = super::snapshot_windows_fast().await;
        #[cfg(test)]
        let fresh = self.fresh;
        if fresh.len() != windows.len()
            || !fresh.iter().zip(windows).all(|(x, y)| {
                x.pid == y.pid
                    && x.window_id == y.window_id
                    && x.app_name == y.app_name
                    && x.title == y.title
                    && x.is_foreground == y.is_foreground
            })
        {
            return None;
        }
        Some(TurnDecision {
            kind: DuplexKind::Reply,
            reply: tr!("computer.duplex_reply_default"),
            undo_steps: 1,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    const TEXT: &str = "切到三维建模软件";
    fn windows() -> Vec<Target> {
        serde_json::from_value(json!([
          {"app_name":"Blender","pid":1,"window_id":11,"title":"fixture-private"},
          {"app_name":"Maya","pid":2,"window_id":22,"title":"fixture-private"}
        ]))
        .unwrap()
    }
    async fn fixture(case: &str) -> (Config, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
        let mut fresh = windows();
        if case == "stale" {
            fresh[0].window_id += 1
        }
        let answer = json!({"model":if case=="version"{"other"}else{MODEL},
          "answers":{"route":{"type":"choice","choice":if case=="delegate"{"delegate"}else{"clarify"},"confidence":if case=="low"{0.80}else{0.99}}}});
        let status = if case == "429" {
            "429 Too Many Requests"
        } else {
            "200 OK"
        };
        let late = case == "late";
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![];
            loop {
                assert!(sock.read_buf(&mut buf).await.unwrap() > 0);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    && let Ok(body) = serde_json::from_slice::<serde_json::Value>(&buf[pos + 4..])
                {
                    assert_eq!(body["model"], MODEL);
                    assert!(!body.to_string().contains("fixture-private"));
                    assert!(!body.to_string().contains(TEXT));
                    break;
                }
            }
            if late {
                tokio::time::sleep(BUDGET + Duration::from_millis(100)).await
            }
            let body = answer.to_string();
            let _=sock.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await;
        });
        (
            Config {
                key: "fixture".into(),
                endpoint,
                fresh,
            },
            server,
        )
    }

    #[tokio::test]
    async fn only_a_current_high_confidence_clarification_can_return_a_reply() {
        for case in ["ok", "low", "delegate", "version", "429", "late", "stale"] {
            let (cfg, server) = fixture(case).await;
            let result = cfg.clarify(TEXT, &windows()).await;
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
            if case == "ok" {
                let d = result.unwrap();
                assert_eq!(d.kind, DuplexKind::Reply);
                assert!(!d.reply.is_empty() && d.goal.is_empty() && d.app.is_empty());
                assert!(!d.launch && d.tasks.is_empty() && d.schedule.is_none());
            } else {
                assert!(result.is_none(), "{case}")
            }
        }
    }

    #[test]
    fn no_ordinary_action_or_compound_request_is_eligible() {
        for text in [
            "停止",
            "切到第二个窗口",
            "切到建模软件，再过五分钟提醒我休息",
            "五分钟后提醒我喝水",
            "切到浏览器删除记录",
        ] {
            assert!(category(text).is_none());
        }
    }
}
