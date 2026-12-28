// SPDX-License-Identifier: MIT

use super::super::{Config, RUNTIME_DIR};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::{Pid, User},
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

struct OwnedChild {
    name: &'static str,
    child: Child,
    group: Pid,
}

// 仅登记本服务创建的资源；启动中途失败，也能按已登记的部分清理。
#[derive(Default)]
pub(super) struct Session {
    children: Vec<OwnedChild>,
    directory: Option<PathBuf>,
}

impl Session {
    pub async fn start(&mut self, config: &Config, user: &User) -> io::Result<(u32, String)> {
        for program in [
            Path::new("/usr/bin/Xvfb"),
            Path::new("/usr/bin/xauth"),
            Path::new("/usr/bin/dbus-daemon"),
            Path::new("/usr/bin/openbox"),
            &config.wechat_path,
        ] {
            if !program.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("missing runtime dependency: {}", program.display()),
                ));
            }
        }
        let mut random = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let cookie: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let directory =
            Path::new(RUNTIME_DIR).join(format!("session-{}-{}", std::process::id(), &cookie[..8]));
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        self.directory = Some(directory.clone());
        let authority = directory.join("Xauthority");
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&authority)?;
        let mut environment = BTreeMap::<OsString, OsString>::new();
        for (key, value) in [
            ("HOME", user.dir.as_os_str()),
            ("USER", user.name.as_ref()),
            ("LOGNAME", user.name.as_ref()),
            ("PATH", "/usr/local/bin:/usr/bin:/bin".as_ref()),
            ("LANG", config.locale.as_ref()),
            ("LC_ALL", config.locale.as_ref()),
            (
                "LANGUAGE",
                if config.locale == "zh_CN.UTF-8" {
                    "zh_CN:zh"
                } else {
                    "en_US:en"
                }
                .as_ref(),
            ),
            ("QT_QPA_PLATFORM", "xcb".as_ref()),
            ("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1".as_ref()),
            ("XDG_RUNTIME_DIR", directory.as_os_str()),
            ("XAUTHORITY", authority.as_os_str()),
        ] {
            environment.insert(key.into(), value.into());
        }
        // Xvfb 启动时就会读取认证文件，但实际显示号要等 -displayfd 才能知道。
        // 先用临时显示号写入同一 cookie，拿到实际显示号后再补上客户端可匹配的记录。
        self.authorize(&authority, ":0", &cookie, &environment, &user.dir)
            .await?;
        let mut xvfb = self.command("/usr/bin/Xvfb", &environment, &user.dir, "xvfb")?;
        // -displayfd 让 Xvfb 自选空闲显示号；-noreset 避免暂时没有 X 客户端连接时
        // 重置服务器、丢失认证状态，导致后续微信或自动化工具无法连接。
        xvfb.args([
            ":87", // Keep WSLg display :0 free for interactive applications.
            "-displayfd",
            "1",
            "-screen",
            "0",
            "1280x800x24",
            "-noreset",
            "-nolisten",
            "tcp",
            "-auth",
        ])
        .arg(&authority)
        .stdout(Stdio::piped());
        let index = self.spawn("Xvfb", xvfb)?;
        let display = self.read_line(index).await?;
        let number = display
            .parse::<u16>()
            .map_err(|_| io::Error::other("Xvfb returned an invalid display number"))?;
        let display = format!(":{number}");
        self.authorize(&authority, &display, &cookie, &environment, &user.dir)
            .await?;
        environment.insert("DISPLAY".into(), display.into());

        let mut dbus = self.command("/usr/bin/dbus-daemon", &environment, &user.dir, "dbus")?;
        dbus.args([
            "--session",
            "--nofork",
            "--nopidfile",
            "--print-address=1",
            "--nosyslog",
        ])
        .stdout(Stdio::piped());
        let index = self.spawn("D-Bus", dbus)?;
        // 这里直接管理 dbus-daemon，等价的会话地址需由我们读出并传给后续子进程，
        // 不能期待 shell 或 dbus-run-session 自动修改当前 Rust 进程的环境。
        let address = self.read_line(index).await?;
        if !address.starts_with("unix:") || address.len() > 4096 {
            return Err(io::Error::other(
                "D-Bus returned an invalid session address",
            ));
        }
        environment.insert("DBUS_SESSION_BUS_ADDRESS".into(), address.clone().into());
        let openbox = self.command("/usr/bin/openbox", &environment, &user.dir, "openbox")?;
        self.spawn("Openbox", openbox)?;
        let wechat = self.command(&config.wechat_path, &environment, &user.dir, "wechat")?;
        let index = self.spawn("WeChat", wechat)?;
        Ok((
            self.children[index].child.id().expect("new child PID"),
            address,
        ))
    }

    fn command(
        &self,
        path: impl AsRef<std::ffi::OsStr>,
        environment: &BTreeMap<OsString, OsString>,
        home: &Path,
        log_name: &str,
    ) -> io::Result<Command> {
        let logfile = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(
                self.directory
                    .as_ref()
                    .unwrap()
                    .join(format!("{log_name}.log")),
            )?;
        let mut command = Command::new(path);
        // 清空调用方的桌面、D-Bus 等环境，只传入本会话的已知值，避免连接到别的桌面。
        command
            .env_clear()
            .envs(environment)
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(logfile.try_clone()?)
            .stderr(logfile)
            .kill_on_drop(true)
            .process_group(0);
        Ok(command)
    }

    async fn authorize(
        &self,
        authority: &Path,
        display: &str,
        cookie: &str,
        environment: &BTreeMap<OsString, OsString>,
        home: &Path,
    ) -> io::Result<()> {
        let mut command = Command::new("/usr/bin/xauth");
        command
            .env_clear()
            .envs(environment)
            .current_dir(home)
            .args(["-f"])
            .arg(authority)
            .args(["add", display, "MIT-MAGIC-COOKIE-1", cookie])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let status = timeout(Duration::from_secs(5), command.status())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "xauth timed out"))??;
        if !status.success() {
            return Err(io::Error::other(
                "xauth could not prepare the virtual display authorization",
            ));
        }
        Ok(())
    }

    fn spawn(&mut self, name: &'static str, mut command: Command) -> io::Result<usize> {
        let child = command
            .spawn()
            .map_err(|error| io::Error::new(error.kind(), format!("failed to launch {name}")))?;
        // command() 的 process_group(0) 让子进程成为组长；按组清理而非只杀直接子进程，
        // 才能一并处理仍留在该组中的辅助进程。
        let group = Pid::from_raw(child.id().unwrap() as i32);
        self.children.push(OwnedChild { name, child, group });
        Ok(self.children.len() - 1)
    }

    async fn read_line(&mut self, index: usize) -> io::Result<String> {
        let stdout = self.children[index]
            .child
            .stdout
            .take()
            .expect("piped startup output");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        timeout(Duration::from_secs(10), reader.read_line(&mut line))
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "runtime component startup timed out",
                )
            })??;
        if line.len() > 4096 || line.trim().is_empty() {
            return Err(io::Error::other(
                "runtime component did not report readiness; check its private runtime log",
            ));
        }
        Ok(line.trim().into())
    }

    pub fn check(&mut self) -> io::Result<()> {
        for process in &mut self.children {
            if let Some(status) = process.child.try_wait()? {
                return Err(io::Error::other(format!(
                    "{} exited ({status}); automatic restart is disabled",
                    process.name
                )));
            }
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) {
        // 先让微信正常退出，此时显示和总线仍可用；随后按依赖的逆序回收其余进程组。
        if let Some(process) = self.children.last_mut()
            && process.name == "WeChat"
        {
            let _ = killpg(process.group, Signal::SIGTERM);
            let _ = timeout(Duration::from_secs(5), process.child.wait()).await;
        }
        for process in self.children.iter().rev() {
            let _ = killpg(process.group, Signal::SIGTERM);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        for process in self.children.iter().rev() {
            let _ = killpg(process.group, Signal::SIGKILL);
        }
        for process in &mut self.children {
            let _ = timeout(Duration::from_secs(2), process.child.wait()).await;
        }
        self.children.clear();
        if let Some(directory) = &self.directory {
            let _ = fs::remove_file(directory.join("Xauthority"));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Drop 不能 await，作为启动取消或意外退出的兜底，直接终止尚未清理的进程组。
        // 正常停止走 shutdown()，会先给客户端退出和进程回收留出时间。
        for process in self.children.iter().rev() {
            let _ = killpg(process.group, Signal::SIGKILL);
        }
        if let Some(directory) = &self.directory {
            let _ = fs::remove_file(directory.join("Xauthority"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleeper() -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 60 & printf '%s\\n' \"$!\"; wait"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        command
    }

    async fn assert_stopped(pid: u32) {
        for _ in 0..30 {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat"));
            if stat
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
                || stat.as_ref().is_ok_and(|text| text.contains(") Z "))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("owned descendant {pid} was not stopped");
    }

    #[tokio::test]
    async fn shutdown_stops_owned_descendants_and_preserves_external_process() {
        let mut external = Command::new("/bin/sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut session = Session::default();
        let index = session.spawn("fixture", sleeper()).unwrap();
        let descendant = session.read_line(index).await.unwrap().parse().unwrap();
        session.shutdown().await;
        assert_stopped(descendant).await;
        assert!(external.try_wait().unwrap().is_none());
        external.kill().await.unwrap();
    }

    #[tokio::test]
    async fn dropping_partial_startup_stops_already_spawned_descendants() {
        let mut session = Session::default();
        let index = session.spawn("fixture", sleeper()).unwrap();
        let descendant = session.read_line(index).await.unwrap().parse().unwrap();
        drop(session);
        assert_stopped(descendant).await;
    }
}
