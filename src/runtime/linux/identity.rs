// SPDX-License-Identifier: MIT

use super::super::{CONFIG_PATH, Config, LOCK_PATH, RUNTIME_DIR, lock::InstanceLock};
use nix::unistd::{Uid, User};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) fn load_config() -> io::Result<Config> {
    let parent = fs::symlink_metadata(Path::new(CONFIG_PATH).parent().unwrap())?;
    if !parent.is_dir() || parent.uid() != 0 || parent.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "configuration directory must be root-owned and not writable by group or others",
        ));
    }
    let file = File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(CONFIG_PATH)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "cannot open /etc/wechat-ui-daemon/config; run scripts/install.sh first",
            )
        })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "configuration must be a root-owned regular file, not writable by group or others",
        ));
    }
    let mut contents = String::new();
    file.take(65_537).read_to_string(&mut contents)?;
    if contents.len() > 65_536 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "configuration is too large",
        ));
    }
    Config::parse(&contents)
}

pub(super) fn fixed_user(config: &Config) -> io::Result<User> {
    let user = User::from_name(&config.run_user)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "configured runtime user does not exist",
        )
    })?;
    if user.uid.is_root() || Uid::current() != user.uid || Uid::effective() != user.uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "run through wechat-ui-daemon.service as configured user {}; other users must call the existing HTTP service",
                config.run_user
            ),
        ));
    }
    if !user.dir.is_absolute() || !user.dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "runtime user's home directory does not exist",
        ));
    }
    Ok(user)
}

pub(super) fn machine_lock(user: &User) -> io::Result<InstanceLock> {
    let parent = fs::symlink_metadata(Path::new(LOCK_PATH).parent().unwrap())?;
    if !parent.is_dir()
        || parent.uid() != 0
        || (parent.mode() & 0o022 != 0 && parent.mode() & 0o1000 == 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "machine-wide lock directory must be root-owned and protect files from unlinking by other users",
        ));
    }
    let file = File::options().read(true).write(true).custom_flags(nix::libc::O_NOFOLLOW).open(LOCK_PATH)
        .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "cannot open machine-wide lock; run scripts/install.sh or systemd-tmpfiles --create"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.gid() != user.gid.as_raw()
        || metadata.mode() & 0o007 != 0
        || metadata.nlink() != 1
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "machine-wide lock must be a root-owned regular file accessible only to the runtime group",
        ));
    }
    InstanceLock::acquire(file)
}

pub(super) fn check_runtime_dir(user: &User) -> io::Result<()> {
    let metadata = fs::symlink_metadata(RUNTIME_DIR)?;
    if !metadata.is_dir() || metadata.uid() != user.uid.as_raw() || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "runtime directory must belong to the configured user with mode 0700",
        ));
    }
    Ok(())
}
