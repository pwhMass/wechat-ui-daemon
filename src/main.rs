// SPDX-License-Identifier: MIT

use std::{error::Error, io};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let subscriber = tracing_subscriber::fmt().with_env_filter(
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
    );
    match std::env::var("WECHAT_UI_LOG_FORMAT").as_deref() {
        Ok("json") => subscriber.json().init(),
        Ok("text") | Err(std::env::VarError::NotPresent) => subscriber.init(),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WECHAT_UI_LOG_FORMAT must be text or json",
            )
            .into());
        }
    }

    let args: Vec<_> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["run"] => wechat_ui_daemon::runtime::run().await,
        ["--help"] | ["-h"] => {
            println!(
                "wechat-ui-daemon [run]\n\nLinux service: fixed user, machine-wide lock, managed headless WeChat.\nConfiguration: /etc/wechat-ui-daemon/config\nInstall: sudo scripts/install.sh --binary <path> [--user <user>]\n\n--help     Show help\n--version  Show version"
            );
            Ok(())
        }
        ["--version"] | ["-V"] => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown arguments; use --help").into())
        }
    }
}
