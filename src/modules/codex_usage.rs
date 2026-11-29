use crate::runtime;
use chrono::{DateTime, Local};
use gtk4::prelude::*;
use serde_json::Value;
use std::io::ErrorKind;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const WEEK_MINUTES: u64 = 7 * 24 * 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Loading,
    MissingCli,
    Unavailable,
    Ready(Usage),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Usage {
    short: Option<Window>,
    weekly: Option<Window>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    minutes: u64,
    remaining: u64,
    resets_at: Option<i64>,
}

pub fn init(container: &gtk4::Box) {
    let label = gtk4::Label::new(Some("Codex …"));
    label.set_widget_name("codex-usage");
    label.add_css_class("btn");
    container.append(&label);

    // One account request per refresh, regardless of the number of monitors.
    static USAGE: LazyLock<watch::Receiver<Status>> = LazyLock::new(start_worker);
    let mut rx = (*USAGE).clone();
    let label = label.downgrade();
    glib::MainContext::default().spawn_local(async move {
        loop {
            let status = *rx.borrow_and_update();
            let Some(widget) = label.upgrade() else {
                break;
            };
            render(&widget, status);
            drop(widget);
            if rx.changed().await.is_err() {
                break;
            }
        }
    });
}

fn start_worker() -> watch::Receiver<Status> {
    let (tx, rx) = watch::channel(Status::Loading);
    runtime::handle().spawn(async move {
        loop {
            let status = fetch_usage().await;
            tx.send_if_modified(|current| {
                if *current == status {
                    return false;
                }
                *current = status;
                true
            });
            sleep(REFRESH_INTERVAL).await;
        }
    });
    rx
}

async fn fetch_usage() -> Status {
    let mut child = match Command::new("codex")
        .args(["app-server", "--listen", "stdio://"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == ErrorKind::NotFound => return Status::MissingCli,
        Err(_) => return Status::Unavailable,
    };

    let stdin = child.stdin.take().expect("piped Codex stdin");
    let stdout = child.stdout.take().expect("piped Codex stdout");
    let usage = timeout(REQUEST_TIMEOUT, read_usage(stdin, stdout)).await;
    // Dropping the stdio pipes asks the server to exit. Reap it even if it stalls.
    if timeout(Duration::from_secs(1), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    match usage {
        Ok(Some(usage)) => Status::Ready(usage),
        _ => Status::Unavailable,
    }
}

async fn read_usage(mut stdin: ChildStdin, stdout: ChildStdout) -> Option<Usage> {
    let mut lines = BufReader::new(stdout).lines();
    let initialize = concat!(
        r#"{"id":0,"method":"initialize","params":{"clientInfo":{"name":"vibebar-p4","version":""#,
        env!("CARGO_PKG_VERSION"),
        "\"}}}\n",
    );
    stdin.write_all(initialize.as_bytes()).await.ok()?;
    read_response(&mut lines, 0).await?;
    stdin
        .write_all(b"{\"method\":\"initialized\",\"params\":{}}\n{\"id\":1,\"method\":\"account/rateLimits/read\"}\n")
        .await
        .ok()?;
    parse_usage(&read_response(&mut lines, 1).await?)
}

async fn read_response(lines: &mut Lines<BufReader<ChildStdout>>, id: u64) -> Option<Value> {
    while let Some(line) = lines.next_line().await.ok()? {
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message["id"].as_u64() == Some(id) {
            return message.get_mut("result").map(Value::take);
        }
    }
    None
}

fn parse_usage(result: &Value) -> Option<Usage> {
    let legacy = &result["rateLimits"];
    let snapshot = result["rateLimitsByLimitId"]
        .get("codex")
        .filter(|value| value.is_object())
        .or_else(|| {
            legacy["limitId"]
                .as_str()
                .is_none_or(|id| id == "codex")
                .then_some(legacy)
        })?;

    let mut usage = Usage::default();
    for key in ["primary", "secondary"] {
        let window = &snapshot[key];
        let (Some(minutes), Some(used)) = (
            window["windowDurationMins"].as_u64(),
            window["usedPercent"].as_u64(),
        ) else {
            continue;
        };
        let window = Window {
            minutes,
            remaining: 100u64.saturating_sub(used),
            resets_at: window["resetsAt"].as_i64(),
        };
        if minutes == WEEK_MINUTES {
            usage.weekly = Some(window);
        } else if (1..WEEK_MINUTES).contains(&minutes)
            && usage.short.is_none_or(|short| minutes < short.minutes)
        {
            usage.short = Some(window);
        }
    }
    (usage.short.is_some() || usage.weekly.is_some()).then_some(usage)
}

fn render(label: &gtk4::Label, status: Status) {
    label.set_visible(status != Status::MissingCli);
    match status {
        Status::Loading | Status::MissingCli => {}
        Status::Unavailable => {
            label.set_label("Codex —");
            label.set_tooltip_text(Some(
                "Codex usage unavailable. Check that the Codex CLI is signed in to ChatGPT.",
            ));
        }
        Status::Ready(usage) => {
            let short = usage.short.map_or_else(
                || "Short —".into(),
                |window| format!("{} {}%", window_length(window.minutes), window.remaining),
            );
            let weekly = usage
                .weekly
                .map_or_else(|| "7d —".into(), |window| format!("7d {}%", window.remaining));
            label.set_label(&format!("Codex {short} · {weekly}"));
            label.set_tooltip_text(Some(&format!(
                "Codex quota remaining\n{}\n{}",
                window_detail(usage.short, "Short window"),
                window_detail(usage.weekly, "Weekly window"),
            )));
        }
    }
}

fn window_length(minutes: u64) -> String {
    if minutes.is_multiple_of(60) {
        format!("{}h", minutes / 60)
    } else {
        format!("{minutes}m")
    }
}

fn window_detail(window: Option<Window>, name: &str) -> String {
    let Some(window) = window else {
        return format!("{name}: unavailable");
    };
    let left = format!("{name}: {}% left", window.remaining);
    match window.resets_at.and_then(|secs| DateTime::from_timestamp(secs, 0)) {
        Some(reset) => format!(
            "{left} · resets {}",
            reset.with_timezone(&Local).format("%a %H:%M")
        ),
        None => left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shows_remaining_codex_usage_by_window_duration() {
        let result = json!({
            "rateLimits": { "limitId": "codex_other", "primary": {
                "windowDurationMins": 300, "usedPercent": 99
            } },
            "rateLimitsByLimitId": { "codex": {
                "primary": { "windowDurationMins": 10080, "usedPercent": 23 },
                "secondary": { "windowDurationMins": 300, "usedPercent": 8, "resetsAt": 1780000000 }
            } }
        });
        let usage = parse_usage(&result).unwrap();
        assert_eq!(usage.short.unwrap().remaining, 92);
        assert_eq!(usage.short.unwrap().resets_at, Some(1780000000));
        assert_eq!(usage.weekly.unwrap().remaining, 77);
    }

    #[test]
    fn legacy_weekly_only_does_not_invent_a_short_window() {
        let result = json!({ "rateLimits": { "primary": {
            "windowDurationMins": 10080, "usedPercent": 100
        }, "secondary": null } });
        let usage = parse_usage(&result).unwrap();
        assert!(usage.short.is_none());
        assert_eq!(usage.weekly.unwrap().remaining, 0);
    }
}
