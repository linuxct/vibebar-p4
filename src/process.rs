use nix::errno::Errno;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::process::Command;
use tokio::task::JoinHandle;

/// Call once on the main thread before any commands are launched. execv keeps
/// existing children but discards their Rust waiters, so adopt just those PIDs.
pub fn reap_inherited_children() {
    match std::fs::read_to_string("/proc/thread-self/children") {
        Ok(children) => {
            let children = children
                .split_whitespace()
                .filter_map(|pid| pid.parse::<i32>().ok().map(Pid::from_raw))
                .collect::<Vec<_>>();
            if !children.is_empty() {
                reap_children(children);
            }
        }
        Err(error) => eprintln!("[process] cannot discover inherited children: {error}"),
    }
}

fn reap_children(mut children: Vec<Pid>) -> JoinHandle<()> {
    crate::runtime::handle().spawn(async move {
        while !children.is_empty() {
            children.retain(|pid| match waitpid(*pid, Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::StillAlive) | Err(Errno::EINTR) => true,
                Ok(_) | Err(Errno::ECHILD) => false,
                Err(error) => {
                    eprintln!("[process] cannot reap inherited child {pid}: {error}");
                    false
                }
            });
            if !children.is_empty() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    })
}

/// Launch a UI action and reap its child on the shared runtime. Dropping the
/// returned task handle detaches the waiter; it does not abandon the child.
/// Do not use a global SIGCHLD handler: output()/status() callers own their waits.
pub fn spawn(program: &str, args: &[&str]) -> JoinHandle<io::Result<ExitStatus>> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null());
    let program = program.to_owned();
    crate::runtime::handle().spawn(async move {
        let result = command.status().await;
        match &result {
            Err(error) => eprintln!("[process] {program}: {error}"),
            Ok(status) if !status.success() => eprintln!("[process] {program}: {status}"),
            _ => {}
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "vibebar-process-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn reaps_a_burst_of_children_and_preserves_exit_status() {
        let dir = TestDir::new();
        let mut children = Vec::new();
        for index in 0..32 {
            let pid_file = dir.0.join(index.to_string());
            let code = (index % 2).to_string();
            let task = spawn(
                "sh",
                &[
                    "-c",
                    "echo $$ > \"$1\"; exit \"$2\"",
                    "sh",
                    pid_file.to_str().unwrap(),
                    &code,
                ],
            );
            children.push((task, pid_file, index % 2));
        }
        for (task, pid_file, code) in children {
            let status = tokio::time::timeout(Duration::from_secs(10), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(status.code(), Some(code));
            let pid = std::fs::read_to_string(pid_file)
                .unwrap()
                .trim()
                .parse::<i32>()
                .unwrap();
            assert_eq!(
                waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG)),
                Err(Errno::ECHILD)
            );
        }
    }

    #[tokio::test]
    async fn detached_waiter_reaps_child_without_stealing_other_statuses() {
        let dir = TestDir::new();
        let pid_file = dir.0.join("pid");
        let task = spawn(
            "sh",
            &["-c", "echo $$ > \"$1\"", "sh", pid_file.to_str().unwrap()],
        );
        drop(task);
        let unrelated = Command::new("sh")
            .args(["-c", "echo output; exit 7"])
            .output()
            .await
            .unwrap();
        assert_eq!(unrelated.status.code(), Some(7));
        assert_eq!(unrelated.stdout, b"output\n");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = pid.trim().parse::<u32>()
                    && !std::path::Path::new(&format!("/proc/{pid}")).exists()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reports_spawn_failure() {
        let dir = TestDir::new();
        let result = spawn(dir.0.join("missing").to_str().unwrap(), &[])
            .await
            .unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn reaps_children_whose_waiters_were_lost_on_restart() {
        // Simulate execv discarding both running and already-exited handles.
        let running = std::process::Command::new("sleep")
            .arg("0.3")
            .spawn()
            .unwrap();
        let exited = std::process::Command::new("true").spawn().unwrap();
        let pids = vec![
            Pid::from_raw(running.id() as i32),
            Pid::from_raw(exited.id() as i32),
        ];
        drop(running);
        drop(exited);
        tokio::time::timeout(Duration::from_secs(10), reap_children(pids.clone()))
            .await
            .unwrap()
            .unwrap();
        for pid in pids {
            assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
        }
    }
}
