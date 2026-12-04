// SPDX-License-Identifier: MIT

use crate::error::ReadError;
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

pub(crate) fn start_time(pid: u32) -> io::Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // stat 的第 2 字段 comm 可含空格和括号，不能直接按空格切整行。
    // 最后一个 ") " 之后从第 3 字段 state 开始，第 22 字段 starttime 的偏移为 19。
    stat_fields(&stat)
        .and_then(|mut fields| fields.nth(19))
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| io::Error::other("cannot read process start identity"))
}

pub(crate) fn stat_fields(stat: &str) -> Option<impl Iterator<Item = &str>> {
    stat.rsplit_once(") ")
        .map(|(_, fields)| fields.split_whitespace())
}

pub(crate) fn read_environment(pid: u32) -> io::Result<Vec<u8>> {
    fs::read(format!("/proc/{pid}/environ"))
}

pub(crate) fn env_value<'a>(environment: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    environment
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(key)?.strip_prefix(b"="))
}

pub(crate) fn has_wechat_comm(proc_dir: &Path) -> bool {
    fs::read_to_string(proc_dir.join("comm")).is_ok_and(|name| name.trim() == "wechat")
}

fn process_matches(pid: u32, uid: u32) -> bool {
    let path = format!("/proc/{pid}");
    fs::metadata(&path).is_ok_and(|metadata| metadata.uid() == uid)
        && has_wechat_comm(Path::new(&path))
}

pub(crate) fn find_wechat(pid: Option<u32>, expected_start: Option<u64>) -> Result<u32, ReadError> {
    let uid = fs::metadata("/proc/self")
        .map_err(|_| ReadError::ProcessNotFound)?
        .uid();
    if let Some(pid) = pid {
        if expected_start.is_some_and(|expected| start_time(pid).ok() != Some(expected)) {
            return Err(ReadError::ProcessNotFound);
        }
        return process_matches(pid, uid)
            .then_some(pid)
            .ok_or(ReadError::ProcessNotFound);
    }
    let matches: Vec<_> = fs::read_dir("/proc")
        .map_err(|_| ReadError::ProcessNotFound)?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| process_matches(*pid, uid))
        .collect();
    match matches.as_slice() {
        [] => Err(ReadError::ProcessNotFound),
        [pid] => Ok(*pid),
        _ => Err(ReadError::AmbiguousProcesses),
    }
}
