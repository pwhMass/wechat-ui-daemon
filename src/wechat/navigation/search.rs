// SPDX-License-Identifier: MIT
//! Search result headings are semantic boundaries, including non-chat sections.

use crate::{
    error::ReadError,
    wechat::{ChatType, ConversationTarget},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Contacts,
    Groups,
    Features,
    Network,
    Excluded,
}

pub(crate) fn heading(name: &str) -> Option<Section> {
    Some(match name {
        "联系人" | "Contacts" => Section::Contacts,
        "群聊" | "Group Chats" | "Groups" => Section::Groups,
        "功能" | "Functions" | "Features" => Section::Features,
        "搜索网络结果" | "Search Web Results" | "Search web results" | "Search Web" => {
            Section::Network
        }
        "更多" | "查看更多" | "显示更多" | "聊天记录" | "搜索聊天记录" | "More" | "View More"
        | "Chat History" => Section::Excluded,
        _ => return None,
    })
}

pub(crate) fn accepts(target: &ConversationTarget, section: Option<Section>) -> bool {
    match target {
        ConversationTarget::FileTransfer {} => section == Some(Section::Features),
        ConversationTarget::Name { name, chat_type } => match chat_type {
            Some(ChatType::Contact) => section == Some(Section::Contacts),
            Some(ChatType::Group) => section == Some(Section::Groups),
            None => {
                matches!(section, Some(Section::Contacts | Section::Groups))
                    || (section == Some(Section::Features)
                        && ["文件传输助手", "File Transfer"].contains(&name.as_str()))
            }
        },
    }
}

/// Preserve all exact matches until the entire sampled local result set is checked.
pub(crate) fn unique<T>(matches: Vec<T>) -> Result<Option<T>, ReadError> {
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.into_iter().next()),
        _ => Err(ReadError::AmbiguousTarget),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(
        rows: &[&str],
        target: ConversationTarget,
        query: &str,
    ) -> Result<Option<usize>, ReadError> {
        let mut section = None;
        let mut matches = Vec::new();
        for (i, name) in rows.iter().enumerate() {
            if let Some(h) = heading(name) {
                section = Some(h);
            } else if *name == query && accepts(&target, section) {
                matches.push(i);
            }
        }
        unique(matches)
    }

    #[test]
    fn network_history_and_more_do_not_inherit_the_previous_section() {
        let rows = [
            "群聊",
            "合成目标",
            "搜索网络结果",
            "合成目标",
            "聊天记录",
            "合成目标",
            "更多",
            "合成目标",
        ];
        assert_eq!(
            select(
                &rows,
                ConversationTarget::Name {
                    name: "合成目标".into(),
                    chat_type: None
                },
                "合成目标"
            ),
            Ok(Some(1))
        );
        assert_eq!(
            select(
                &["功能", "文件传输助手", "搜索网络结果", "文件传输助手"],
                ConversationTarget::FileTransfer {},
                "文件传输助手"
            ),
            Ok(Some(1))
        );
        assert_eq!(
            select(
                &[
                    "Features",
                    "File Transfer",
                    "Search Web Results",
                    "File Transfer"
                ],
                ConversationTarget::FileTransfer {},
                "File Transfer"
            ),
            Ok(Some(1))
        );
    }

    #[test]
    fn duplicates_across_contacts_and_groups_are_ambiguous() {
        let target = || ConversationTarget::Name {
            name: "合成目标".into(),
            chat_type: None,
        };
        assert_eq!(
            select(
                &["联系人", "合成目标", "群聊", "合成目标"],
                target(),
                "合成目标"
            ),
            Err(ReadError::AmbiguousTarget)
        );
        assert_eq!(
            select(&["联系人", "合成目标", "合成目标"], target(), "合成目标"),
            Err(ReadError::AmbiguousTarget)
        );
        assert_eq!(
            select(&["搜索网络结果", "合成目标"], target(), "合成目标"),
            Ok(None)
        );
        assert_eq!(
            select(&["联系人", "合成目标甲"], target(), "合成目标"),
            Ok(None)
        );
    }

    #[test]
    fn explicit_type_resolves_cross_section_names_but_not_same_section_duplicates() {
        let target = |chat_type| ConversationTarget::Name {
            name: "同名目标".into(),
            chat_type: Some(chat_type),
        };
        let rows = [
            "联系人",
            "同名目标",
            "群聊",
            "同名目标",
            "搜索网络结果",
            "同名目标",
        ];
        assert_eq!(
            select(&rows, target(ChatType::Contact), "同名目标"),
            Ok(Some(1))
        );
        assert_eq!(
            select(&rows, target(ChatType::Group), "同名目标"),
            Ok(Some(3))
        );
        assert_eq!(
            select(&["联系人", "同名目标"], target(ChatType::Group), "同名目标"),
            Ok(None)
        );
        assert_eq!(
            select(
                &["群聊", "同名目标", "同名目标"],
                target(ChatType::Group),
                "同名目标"
            ),
            Err(ReadError::AmbiguousTarget)
        );
        assert!(!accepts(
            &target(ChatType::Contact),
            Some(Section::Features)
        ));
    }
}
