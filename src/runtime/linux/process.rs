// SPDX-License-Identifier: MIT

use crate::ui::process_start_time;
use nix::unistd::Uid;
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    os::unix::fs::MetadataExt,
    path::Path,
};

struct ProcessRecord {
    pid: u32,
    parent: u32,
    live: bool,
    wechat: bool,
}

fn roots(records: &[ProcessRecord]) -> Vec<u32> {
    let parents: HashMap<_, _> = records.iter().map(|p| (p.pid, p.parent)).collect();
    let matches: HashSet<_> = records
        .iter()
        .filter(|p| p.live && p.wechat)
        .map(|p| p.pid)
        .collect();
    let mut result: Vec<_> = matches
        .iter()
        .copied()
        .filter(|pid| {
            let mut parent = parents.get(pid).copied().unwrap_or(0);
            let mut seen = HashSet::new();
            while parent != 0 && seen.insert(parent) {
                if matches.contains(&parent) {
                    return false;
                }
                parent = parents.get(&parent).copied().unwrap_or(0);
            }
            true
        })
        .collect();
    result.sort_unstable();
    result
}

pub(super) fn candidates(uid: Uid) -> io::Result<Vec<u32>> {
    let mut result = Vec::new();
    for entry in fs::read_dir("/proc")?.filter_map(Result::ok) {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if !entry.metadata().is_ok_and(|m| m.uid() == uid.as_raw()) {
            continue;
        }
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, fields)) = stat.rsplit_once(") ") else {
            continue;
        };
        let mut fields = fields.split_whitespace();
        let Some(state) = fields.next() else {
            continue;
        };
        let Some(parent) = fields.next().and_then(|field| field.parse().ok()) else {
            continue;
        };
        result.push(ProcessRecord {
            pid,
            parent,
            live: !matches!(state, "Z" | "X"),
            wechat: fs::read_to_string(entry.path().join("comm"))
                .is_ok_and(|name| name.trim() == "wechat"),
        });
    }
    // fork 出的辅助进程在 exec 前可能暂时继承 comm=wechat；沿父链排除这些后代，
    // 只把存活的独立根进程计为实例，避免将客户端启动过程误判为多开。
    Ok(roots(&result))
}

pub(super) fn select(pids: &[u32]) -> io::Result<Option<u32>> {
    match pids {
        [] => Ok(None),
        [pid] => Ok(Some(*pid)),
        _ => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "multiple WeChat instances exist under the configured user; stop the extra instances before starting this service",
        )),
    }
}

pub(super) struct Identity {
    pub pid: u32,
    uid: Uid,
    start_time: u64,
    executable: std::path::PathBuf,
}

impl Identity {
    pub fn capture(pid: u32, uid: Uid, executable: &Path) -> io::Result<Self> {
        let identity = Self {
            pid,
            uid,
            start_time: process_start_time(pid)?,
            executable: fs::canonicalize(executable)?,
        };
        identity.check()?;
        Ok(identity)
    }

    pub fn check(&self) -> io::Result<()> {
        let selected = select(&candidates(self.uid)?)?;
        // 同时核对“唯一实例、PID 启动时间、可执行路径”，防止目标退出后 PID 被复用，
        // 或运行期间出现另一个实例时，自动化继续操作不再明确的目标。
        let same_start = process_start_time(self.pid).ok() == Some(self.start_time);
        let same_executable = fs::read_link(format!("/proc/{}/exe", self.pid))
            .ok()
            .as_ref()
            == Some(&self.executable);
        if selected != Some(self.pid) || !same_start || !same_executable {
            tracing::debug!(
                pid = self.pid,
                selected,
                same_start,
                same_executable,
                "WeChat process identity is not ready or changed"
            );
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the bound WeChat process exited or changed identity",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_helpers_and_zombies_are_not_independent_wechat_instances() {
        let record = |pid, parent, live, wechat| ProcessRecord {
            pid,
            parent,
            live,
            wechat,
        };
        let mut records = vec![
            record(10, 1, true, true),
            record(11, 10, true, true),
            record(12, 10, true, false),
            record(13, 12, true, true),
            record(20, 1, false, true),
        ];
        assert_eq!(roots(&records), vec![10]);
        records.push(record(30, 1, true, true));
        assert_eq!(roots(&records), vec![10, 30]);
        assert!(select(&roots(&records)).is_err());
    }
    #[test]
    fn multiple_candidates_are_a_conflict_instead_of_an_arbitrary_selection() {
        assert_eq!(select(&[]).unwrap(), None);
        assert_eq!(select(&[42]).unwrap(), Some(42));
        assert_eq!(
            select(&[42, 43]).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }
}
