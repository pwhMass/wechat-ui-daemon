// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
use std::net::SocketAddr;

#[cfg(target_os = "linux")]
pub(crate) mod linux;

mod config;
mod lock;

pub use config::Config;

pub const CONFIG_PATH: &str = "/etc/wechat-ui-daemon/config";
pub const LOCK_PATH: &str = "/run/lock/wechat-ui-daemon.lock";
pub const RUNTIME_DIR: &str = "/run/wechat-ui-daemon";

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    {
        linux::run().await
    }

    #[cfg(not(target_os = "linux"))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "managed runtime requires Linux",
        )
        .into())
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn listen_address(config: &Config) -> std::io::Result<SocketAddr> {
    use std::io;
    let value = match std::env::var("WECHAT_UI_LISTEN") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => config.listen.to_string(),
        Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
    };
    let address: SocketAddr = value
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid HTTP listen address"))?;
    if config.auth_required && !address.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "API key authentication requires a loopback listener behind an HTTPS proxy",
        ));
    }
    Ok(address)
}
