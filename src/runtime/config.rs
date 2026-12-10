// SPDX-License-Identifier: MIT

use std::{collections::HashSet, io, net::SocketAddr, path::PathBuf};

#[derive(Debug)]
pub struct Config {
    pub run_user: String,
    pub wechat_path: PathBuf,
    pub listen: SocketAddr,
    pub locale: String,
    pub auth_required: bool,
}

impl Config {
    pub fn parse(contents: &str) -> io::Result<Self> {
        let mut config = Self {
            run_user: String::new(),
            wechat_path: "/opt/wechat/wechat".into(),
            listen: "127.0.0.1:18700".parse().expect("constant address"),
            locale: "zh_CN.UTF-8".into(),
            auth_required: false,
        };
        // 不采用“后一个键覆盖前一个”的规则，重复或未知配置直接拒绝，避免拼写错误
        // 和合并配置时的覆盖悄悄改变运行用户、客户端路径或会话语言。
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
                "locale" => config.locale = value.into(),
                "auth" if value == "required" => config.auth_required = true,
                _ => return Err(invalid()),
            }
        }
        if config.run_user.is_empty()
            || !config
                .run_user
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            || !config.wechat_path.is_absolute()
            || !["zh_CN.UTF-8", "en_US.UTF-8", "C.UTF-8"].contains(&config.locale.as_str())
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
            "run_user=alice\nauth=off",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
        let config = Config::parse("# comment\nrun_user = wechat-test\n").unwrap();
        assert_eq!(config.run_user, "wechat-test");
        assert_eq!(config.locale, "zh_CN.UTF-8");
        assert!(!config.auth_required);
        assert!(
            Config::parse("run_user=wechat-test\nauth=required")
                .unwrap()
                .auth_required
        );
        assert_eq!(
            Config::parse("run_user=wechat-test\nlocale=en_US.UTF-8")
                .unwrap()
                .locale,
            "en_US.UTF-8"
        );
        assert!(Config::parse("run_user=wechat-test\nlocale=arbitrary").is_err());
        assert_eq!(config.wechat_path, PathBuf::from("/opt/wechat/wechat"));
    }
}
