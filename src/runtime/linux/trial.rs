// SPDX-License-Identifier: MIT
//! Scope the managed executable to a single local, explicitly pinned trial.
use super::identity;
use crate::{error::ReadError, wechat::ConversationTarget};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, sync::OnceLock};

static CLIENT: OnceLock<(u32, u64)> = OnceLock::new();

pub(super) fn bind(pid: u32) -> std::io::Result<()> {
    let pin = identity::read_config_file("/etc/wechat-ui-daemon/trial-account")?;
    if pin.trim().len() != 64
        || !pin
            .trim()
            .bytes()
            .all(|x| x.is_ascii_hexdigit() && !x.is_ascii_uppercase())
    {
        return Err(std::io::Error::other("invalid account pin"));
    }
    CLIENT
        .set((pid, crate::linux_process::start_time(pid)?))
        .map_err(|_| std::io::Error::other("trial already bound"))
}

fn account(dir: &Path) -> Option<&str> {
    let name = dir.file_name()?.to_str()?;
    let (id, suffix) = name.rsplit_once('_')?;
    (id.starts_with("wxid_")
        && id.len() > 5
        && suffix.len() == 4
        && suffix.bytes().all(|c| c.is_ascii_hexdigit()))
    .then_some(id)
}

fn matches<'a>(paths: impl Iterator<Item = &'a Path>, expected: &str) -> bool {
    let mut found = false;
    for path in paths {
        let Some(storage) = path.ancestors().find(|p| p.ends_with("db_storage")) else {
            continue;
        };
        let Some(id) = storage.parent().and_then(account) else {
            return false;
        };
        if hex::encode(Sha256::digest(id.as_bytes())) != expected {
            return false;
        }
        found |= path.ends_with("db_storage/session/session.db");
    }
    found
}

pub(crate) fn active() -> bool {
    CLIENT.get().is_some()
}

fn live_link(
    result: std::io::Result<std::path::PathBuf>,
) -> Option<std::io::Result<std::path::PathBuf>> {
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        other => Some(other),
    }
}

pub(crate) fn check(target: &ConversationTarget) -> Result<(), ReadError> {
    let Some(&(pid, start)) = CLIENT.get() else {
        return Ok(());
    }; // library / offline tests
    if !matches!(target, ConversationTarget::FileTransfer {}) {
        return Err(ReadError::InvalidSendRequest);
    }
    let denied = ReadError::LoginSessionChanged;
    if crate::linux_process::start_time(pid).ok() != Some(start) {
        return Err(denied);
    }
    let pin =
        identity::read_config_file("/etc/wechat-ui-daemon/trial-account").map_err(|_| denied)?;
    let paths: Vec<_> = fs::read_dir(format!("/proc/{pid}/fd"))
        .map_err(|_| denied)?
        .filter_map(|fd| match fd {
            Ok(fd) => live_link(fs::read_link(fd.path())),
            Err(e) => Some(Err(e)),
        })
        .collect::<std::io::Result<_>>()
        .map_err(|_| denied)?;
    if !matches(paths.iter().map(|p| p.as_path()), pin.trim()) {
        return Err(denied);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_disappeared_links_are_ignored() {
        use std::io::ErrorKind;
        assert!(live_link(Err(ErrorKind::NotFound.into())).is_none());
        assert!(
            live_link(Err(ErrorKind::PermissionDenied.into()))
                .unwrap()
                .is_err()
        );
        assert_eq!(
            live_link(Ok("live".into())).unwrap().unwrap(),
            Path::new("live")
        );
    }

    #[test]
    fn requires_live_unique_account() {
        let pin = hex::encode(Sha256::digest(b"wxid_test"));
        let a = Path::new("/tmp/wxid_test_1234/db_storage/session/session.db");
        let b = Path::new("/tmp/wxid_other_abcd/db_storage/session/session.db");
        let unknown = Path::new("/tmp/custom/db_storage/session/session.db");
        assert!(matches([a, a].into_iter(), &pin));
        assert!(!matches([a, b].into_iter(), &pin));
        let other_db = Path::new("/tmp/wxid_other_abcd/db_storage/msg/message_0.db");
        assert!(!matches([a, other_db].into_iter(), &pin));
        assert!(!matches([unknown, a].into_iter(), &pin));
        assert!(!matches([b].into_iter(), &pin));
        assert!(!matches([].into_iter(), &pin));
    }
}

#[cfg(test)]
mod route_tests {
    use crate::{
        http,
        ui::{UiConfig, UiService},
    };
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    #[tokio::test]
    async fn trial_has_no_media_or_start_login_routes() {
        let app = http::trial_routes(UiService::start(UiConfig::default()));
        for path in [
            "/v1/messages/send-image",
            "/v1/messages/send-file",
            "/v1/wechat/login/start",
            "/v1/messages/draft",
            "/v1/wechat/ui-tree",
        ] {
            let req = Request::post(path).body(Body::empty()).unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND);
        }
    }
}
