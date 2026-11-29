use crate::modules::ui;
use crate::runtime;
use chrono::{DateTime, Local};
use gtk4::prelude::*;
use gtk4::{EventControllerMotion, Image, Label, Orientation, Popover, PositionType, gio};
use serde_json::Value;
use std::io::ErrorKind;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{Notify, watch};
use tokio::time::{sleep, timeout};

const REFRESH_INTERVAL: Duration = Duration::from_secs(900);
const RETRY_INTERVAL: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const FIVE_HOUR_MINUTES: u64 = 5 * 60;
const WEEK_MINUTES: u64 = 7 * 24 * 60;

static REFRESH: Notify = Notify::const_new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Loading,
    MissingCli,
    Unavailable,
    Ready(Usage),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Usage {
    five_hours: Option<Window>,
    weekly: Option<Window>,
}

impl Usage {
    fn lowest_remaining(self) -> Option<u64> {
        [self.five_hours, self.weekly]
            .into_iter()
            .flatten()
            .map(|window| window.remaining)
            .min()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    remaining: u64,
    resets_at: Option<i64>,
}

pub fn init(container: &gtk4::Box) {
    let btn = ui::empty_button();
    btn.set_widget_name("codex-usage");
    btn.set_overflow(gtk4::Overflow::Visible);
    btn.connect_clicked(|_| REFRESH.notify_one());

    // ChatGPT favicon © OpenAI.
    let bytes = glib::Bytes::from_static(include_bytes!("../assets/chatgpt.svg"));
    let icon = gio::BytesIcon::new(&bytes);
    let icon = Image::from_gicon(&icon);
    icon.set_pixel_size(16);
    let label = Label::new(Some(" …"));
    let content = gtk4::Box::new(Orientation::Horizontal, 0);
    content.add_css_class("module-content");
    content.append(&icon);
    content.append(&label);
    btn.set_child(Some(&content));
    container.append(&btn);

    let popover = Popover::builder()
        .position(PositionType::Top)
        .autohide(false)
        .has_arrow(true)
        .build();
    popover.set_parent(&btn);

    let detail = Label::builder()
        .label("<tt>Loading Codex usage…</tt>")
        .use_markup(true)
        .xalign(0.0)
        .build();
    detail.set_widget_name("popover-label");
    popover.set_child(Some(&detail));

    let motion = EventControllerMotion::new();
    let popup = popover.clone();
    motion.connect_enter(move |_, _, _| popup.popup());
    motion.connect_leave(move |_| popover.popdown());
    btn.add_controller(motion);

    // One account request per refresh, regardless of the number of monitors.
    static USAGE: LazyLock<watch::Receiver<Status>> = LazyLock::new(start_worker);
    let mut rx = (*USAGE).clone();
    let btn = btn.downgrade();
    let label = label.downgrade();
    let detail = detail.downgrade();
    glib::MainContext::default().spawn_local(async move {
        loop {
            let status = *rx.borrow_and_update();
            {
                let (Some(btn), Some(label), Some(detail)) =
                    (btn.upgrade(), label.upgrade(), detail.upgrade())
                else {
                    break;
                };
                btn.set_visible(status != Status::MissingCli);
                render(&label, &detail, status);
            }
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
            let interval = if status == Status::Unavailable {
                RETRY_INTERVAL
            } else {
                REFRESH_INTERVAL
            };
            tokio::select! {
                _ = sleep(interval) => {},
                _ = REFRESH.notified() => {},
            }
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
            remaining: 100u64.saturating_sub(used),
            resets_at: window["resetsAt"].as_i64(),
        };
        match minutes {
            FIVE_HOUR_MINUTES => usage.five_hours = Some(window),
            WEEK_MINUTES => usage.weekly = Some(window),
            _ => {}
        }
    }
    (usage.five_hours.is_some() || usage.weekly.is_some()).then_some(usage)
}

fn render(label: &Label, detail: &Label, status: Status) {
    match status {
        Status::Loading | Status::MissingCli => {}
        Status::Unavailable => {
            label.set_label(" —");
            detail.set_markup(
                "<tt>Codex usage unavailable. Check that the Codex CLI is signed in to ChatGPT.</tt>",
            );
        }
        Status::Ready(usage) => {
            let headline = usage
                .lowest_remaining()
                .map_or_else(|| " —".into(), |remaining| format!(" {remaining}%"));
            label.set_label(&headline);
            detail.set_markup(&format!(
                "<tt>{}\n{}</tt>",
                window_detail(usage.five_hours, "5 hours"),
                window_detail(usage.weekly, "Weekly"),
            ));
        }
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
        assert_eq!(usage.five_hours.unwrap().remaining, 92);
        assert_eq!(usage.five_hours.unwrap().resets_at, Some(1780000000));
        assert_eq!(usage.weekly.unwrap().remaining, 77);
        assert_eq!(usage.lowest_remaining(), Some(77));
    }

    #[test]
    fn a_different_window_does_not_pass_for_five_hours() {
        let result = json!({ "rateLimits": { "primary": {
            "windowDurationMins": 10080, "usedPercent": 100
        }, "secondary": {
            "windowDurationMins": 60, "usedPercent": 10
        } } });
        let usage = parse_usage(&result).unwrap();
        assert!(usage.five_hours.is_none());
        assert_eq!(usage.lowest_remaining(), Some(0));
    }
}
