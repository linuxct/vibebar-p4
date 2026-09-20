use crate::modules::ui;
use futures::StreamExt;
use gtk4::prelude::*;
use gtk4::{EventControllerScroll, EventControllerScrollFlags};
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
use std::cell::RefCell;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

enum Update {
    Percent(u32),
    DisplayOff(bool),
}

pub fn init(container: &gtk4::Box) {
    let (btn, label) = ui::label_button("󰃠 ...%");
    btn.set_widget_name("brightness-module");
    btn.set_visible(false);
    container.append(&btn);

    let Some(device) = find_backlight_device() else {
        return;
    };

    let scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
    let scroll_accum = Rc::new(RefCell::new(0.0));
    let scroll_accum_clone = scroll_accum.clone();

    scroll.connect_scroll(move |_, _, dy| {
        let mut acc = scroll_accum_clone.borrow_mut();
        *acc += dy;

        while *acc <= -1.0 {
            adjust_brightness("5%+");
            *acc += 1.0;
        }

        while *acc >= 1.0 {
            adjust_brightness("5%-");
            *acc -= 1.0;
        }

        glib::Propagation::Stop
    });
    btn.add_controller(scroll);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Update>();
    let (click_tx, click_rx) = tokio::sync::mpsc::unbounded_channel();
    btn.connect_clicked(move |_| {
        let _ = click_tx.send(());
    });
    crate::runtime::handle().spawn(watch_display(tx.clone(), click_rx));

    let mut last_label = String::new();
    let b = btn.clone();
    let label_clone = label.clone();
    gtk4::glib::MainContext::default().spawn_local(async move {
        let mut percent = 0;
        let mut display_off = false;
        while let Some(update) = rx.recv().await {
            match update {
                Update::Percent(value) => percent = value,
                Update::DisplayOff(value) => display_off = value,
            }
            b.set_visible(true);
            let text = if display_off {
                "  off".to_string()
            } else {
                format!("  {}%", percent)
            };
            ui::set_label(&label_clone, &mut last_label, text);
        }
    });

    // Initial read so the bar shows a value before the first inotify event.
    if let Some(percent) = read_brightness_percent(&device) {
        btn.set_visible(true);
        let _ = tx.send(Update::Percent(percent));
    }

    // Reactive updates: watch the sysfs brightness file with inotify and
    // refresh the label only when it changes. Falls back to polling if the
    // kernel/driver does not support inotify on this attribute.
    let device_watcher = device.clone();
    let tx_watcher = tx.clone();
    std::thread::spawn(move || watch_brightness(&device_watcher, tx_watcher));
}

// Keep the fork's display toggle and off indicator, without running swaymsg
// every 500 ms on GTK's main thread. Non-Sway sessions use brightness only.
async fn watch_display(
    tx: tokio::sync::mpsc::UnboundedSender<Update>,
    mut clicks: tokio::sync::mpsc::UnboundedReceiver<()>,
) {
    let Ok(mut connection) = swayipc_async::Connection::new().await else {
        return;
    };
    let Ok(events_connection) = swayipc_async::Connection::new().await else {
        return;
    };
    let Ok(mut events) = events_connection
        .subscribe([swayipc_async::EventType::Output])
        .await
    else {
        return;
    };
    loop {
        if let Ok(outputs) = connection.get_outputs().await {
            let off = outputs
                .iter()
                .find(|output| output.name == "eDP-1")
                .is_some_and(|output| !output.active || !output.power);
            if tx.send(Update::DisplayOff(off)).is_err() {
                break;
            }
        }
        tokio::select! {
            click = clicks.recv() => {
                if click.is_none() { break; }
                let _ = connection.run_command("output eDP-1 toggle").await;
            }
            event = events.next() => {
                if !matches!(event, Some(Ok(_))) { break; }
            }
        }
    }
}

fn watch_brightness(device: &Path, tx: tokio::sync::mpsc::UnboundedSender<Update>) {
    let brightness_path = device.join("brightness");

    // Some sysfs drivers accept a watch but never emit IN_MODIFY. A bounded
    // wait also refreshes those devices, and lets this worker stop with the UI.
    let inotify = Inotify::init(InitFlags::IN_NONBLOCK).and_then(|inotify| {
        inotify
            .add_watch(&brightness_path, AddWatchFlags::IN_MODIFY)
            .map(|_| inotify)
    });

    let mut inotify = inotify.ok();
    while !tx.is_closed() {
        if let Some(watcher) = &inotify {
            let mut fds = [PollFd::new(watcher.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, 5000_u16) {
                Ok(0) => {}
                Ok(_) => {
                    if watcher.read_events().is_err() {
                        inotify = None;
                    }
                }
                Err(nix::errno::Errno::EINTR) => continue,
                Err(_) => inotify = None,
            }
        } else {
            std::thread::sleep(Duration::from_secs(5));
        }
        if let Some(percent) = read_brightness_percent(device)
            && tx.send(Update::Percent(percent)).is_err()
        {
            break;
        }
    }
}

fn adjust_brightness(value: &str) {
    crate::process::spawn("brightnessctl", &["set", value]);
}

fn read_brightness_percent(device: &Path) -> Option<u32> {
    let current = read_u64(device.join("brightness"))?;
    let max = read_u64(device.join("max_brightness"))?;
    if max == 0 {
        return None;
    }

    Some(((current as f64 / max as f64) * 100.0).round() as u32)
}

fn find_backlight_device() -> Option<PathBuf> {
    let entries = std::fs::read_dir("/sys/class/backlight").ok()?;
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .next()
}

fn read_u64(path: PathBuf) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
}
