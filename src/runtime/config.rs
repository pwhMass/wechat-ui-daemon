// SPDX-License-Identifier: MIT

use std::{collections::HashSet, io, net::SocketAddr, path::PathBuf};

#[derive(Debug)]
pub struct Config {
    pub run_user: String,
    pub wechat_path: PathBuf,
    pub listen: SocketAddr,
}

impl Config {
    pub fn parse(contents: &str) -> io::Result<Self> {
        let mut config = Self {
            run_user: String::new(),
            wechat_path: "/opt/wechat/wechat".into(),
            listen: "127.0.0.1:18700".parse().expect("constant address"),
        };
        let mut seen = HashSet::new();
        for line in contents.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or_else(invalid)?;
            let (key, value) = (key.trim(), value.trim());
            if value.is_empty() || !seen.insert(key) {
                return Err(invalid());
            }
            match key {
                "run_user" => config.run_user = value.into(),
                "wechat_path" => config.wechat_path = value.into(),
                "listen" => config.listen = value.parse().map_err(|_| invalid())?,
                _ => return Err(invalid()),
            }
        }
        if config.run_user.is_empty()
            || !config
                .run_user
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            || !config.wechat_path.is_absolute()
        {
            return Err(invalid());
        }
        Ok(config)
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid /etc/wechat-ui-daemon/config",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_missing_identity_duplicate_keys_and_unknown_settings() {
        for text in [
            "listen=127.0.0.1:18700",
            "run_user=alice\nrun_user=bob",
            "run_user=alice\nlock_path=/tmp/private.lock",
            "run_user=alice\nwechat_path=relative",
            "run_user=alice\nlisten=invalid",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
        let config = Config::parse("# comment\nrun_user = wechat-test\n").unwrap();
        assert_eq!(config.run_user, "wechat-test");
        assert_eq!(config.wechat_path, PathBuf::from("/opt/wechat/wechat"));
    }
}
