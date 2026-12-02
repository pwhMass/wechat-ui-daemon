// SPDX-License-Identifier: MIT

#[cfg(any(target_os = "linux", test))]
use std::{fs::File, io};

// Keep the descriptor alive for the entire runtime, including child cleanup.
// Never unlink this file: replacing its inode could permit a second lock owner.
#[cfg(any(target_os = "linux", test))]
pub(super) struct InstanceLock {
    _file: File,
}

#[cfg(any(target_os = "linux", test))]
impl InstanceLock {
    pub(super) fn acquire(file: File) -> io::Result<Self> {
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::AlreadyExists,
                "another wechat-ui-daemon instance holds the machine-wide lock",
            ),
            std::fs::TryLockError::Error(error) => error,
        })?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_independent_owner_then_releases_without_replacing_inode() {
        use std::{fs::OpenOptions, time::SystemTime};
        let name = format!(
            "wechat-lock-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        let first = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let lock = InstanceLock::acquire(first).unwrap();
        let second = File::options().read(true).write(true).open(&path).unwrap();
        assert_eq!(
            InstanceLock::acquire(second).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(lock);
        let third = File::options().read(true).write(true).open(&path).unwrap();
        let lock = InstanceLock::acquire(third).unwrap();
        drop(lock);
        std::fs::remove_file(path).unwrap();
    }
}
