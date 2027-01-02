//! Device removal, recovery decisions and recovery password changes. Copy and rules follow
//! `packages/client/src/identity/copy.ts` and `packages/client/src/lib/secure.ts`.
use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::PathBuf};
use vibeface_client::Directory;
use vibeface_secure::membership::{IdentityKind, Member, PendingRecovery};
use zeroize::Zeroizing;

pub const MANAGE: &str = "设为管理设备";
pub const MANAGE_HINT: &str = "能添加、移除设备，改设置，拦下找回";
pub const MEMBERS: &str = "已加入的设备";
pub const REMOVE: &str = "移除";
pub const REMOVE_NOTICE: &str = "移除后它无法再连接，要再用需重新加入。它已经拿到的内容删不掉。";
pub const SELF_NAME: &str = "这台电脑";
pub const PENDING: &str = "有人正在用恢复文件找回";
pub const OUT_IF_NOT_STOPPED: &str = "不拦下，到时划掉的设备会被移出";
pub const ADDED: &str = "新设备";
pub const CONFIRM: &str = "立即生效";
pub const CONFIRM_ASK: &str = "现在让这次找回立即生效？";
pub const CONFIRM_NOTE: &str =
    "请先确认是你在找回。新设备会立即获得管理权限，标为丢失的设备会被移出。";
pub const CONFIRM_DONE: &str = "已立即生效";
pub const ITS_ME: &str = "是我，收起提醒";
pub const STOP: &str = "拦下";
pub const STOP_ASK: &str = "拦下这次找回？";
pub const STOP_NOTE: &str = "拦下后对方的新恢复文件用不了，设备保持不变";
pub const STOP_DONE: &str = "已拦下";
pub const LEAKED: &str = "恢复文件可能泄露了";
pub const LEAKED_NOTE: &str = "对方还能再试，换密码让旧文件作废";
pub const LATER: &str = "以后再说";
pub const ROTATE: &str = "换恢复密码";
pub const REPLACE_HINT: &str = "要用现在的恢复文件和它的密码，换后旧文件作废";
pub const REPLACED: &str = "已换密码，旧恢复文件已失效";
pub const FILE: &str = "恢复文件";
pub const BY_PHONE: &str = "在手机上完成找回";
pub const BY_PHONE_HINT: &str = "在手机 App 的“用恢复文件找回”里点“指定节点”再粘贴链接";
pub const COPY_LINK: &str = "复制链接";
pub const PICK_FILE: &str = "选一个恢复文件。";
pub const OLD_PASSWORD: &str = "旧密码";
pub const NEW_PASSWORD: &str = "新密码";
pub const AGAIN: &str = "再输入一遍恢复密码";
pub const MISMATCH: &str = "两遍不一致，再输入一遍";
pub const SHORT: &str = "至少 8 个字符";
pub const SECURITY: &str = "安全";
pub const RECOVERY: &str = "找回";
pub const REOPEN: &str = "查看";
pub const NO_RECOVERY: &str = "无待生效";
pub const PASSWORD: &str = "恢复密码";

/// The verified directory as a manager sees it; other devices get none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Governance {
    pub me: String,
    pub entry: String,
    pub recovery_key: String,
    pub members: Vec<Member>,
    pub revoked: Vec<String>,
    pub pending: Option<PendingRecovery>,
    /// When `pending` takes effect on this computer's clock.
    pub effective_at_ms: i64,
    pub recovery_since_ms: Option<i64>,
    pub reminders: Reminders,
    /// A saved identity operation, usually a rotation whose outcome is unknown.
    pub unfinished: bool,
    /// Where a phone can reach this network to recover.
    pub recovery_link: Option<String>,
}

/// Reminders this computer put away or keeps, per network and device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminders {
    /// Only for as long as the app stays open.
    #[serde(skip)]
    pub hidden: Option<String>,
    pub leaked_key: Option<String>,
}

#[derive(Clone)]
pub enum GovernanceCommand {
    Remove {
        device_id: String,
        name: String,
    },
    Decide {
        checkpoint: String,
        approve: bool,
    },
    HideRecovery(String),
    DismissRotateHint,
    Rotate {
        file: PathBuf,
        old_password: Zeroizing<String>,
        new_file: PathBuf,
        new_password: Zeroizing<String>,
    },
    FinishRotation(Zeroizing<String>),
}

impl Governance {
    pub fn from_directory(
        directory: Directory,
        me: &str,
        entry: &str,
        now_ms: i64,
        reminders: Reminders,
        unfinished: bool,
    ) -> Option<Self> {
        let view = directory.view;
        view.manager(me).ok()?;
        let effective_at_ms = view.pending.as_ref().map_or(0, |pending| {
            pending.effective_at_ms as i64 - directory.now_ms as i64 + now_ms
        });
        Some(Self {
            me: me.to_owned(),
            entry: entry.to_owned(),
            recovery_key: view.recovery_key,
            members: view.members,
            revoked: view.revoked.into_iter().map(|r| r.device_id).collect(),
            pending: view.pending,
            effective_at_ms,
            recovery_since_ms: directory.recovery_since_ms.map(|at| at as i64),
            reminders,
            unfinished,
            recovery_link: None,
        })
    }

    /// Any other device, managers included; this one and the node it connects through stay.
    pub fn removable(&self, device_id: &str) -> bool {
        device_id != self.me && device_id != self.entry
    }

    /// The waiting recovery unless its reminder was put away here.
    pub fn reminder(&self) -> Option<&PendingRecovery> {
        self.pending
            .as_ref()
            .filter(|pending| self.reminders.hidden.as_ref() != Some(&pending.checkpoint))
    }

    pub fn rotate_hint(&self) -> bool {
        self.reminders.leaked_key.as_ref() == Some(&self.recovery_key)
    }

    pub fn tags(&self, member: &Member) -> String {
        let mut tags = vec![match member.kind {
            IdentityKind::Node => "节点",
            IdentityKind::Client => "客户端",
        }];
        if member.manage {
            tags.push("管理设备");
        }
        if member.device_id == self.me {
            tags.push(SELF_NAME);
        } else if member.device_id == self.entry {
            tags.push("当前连接");
        }
        tags.join(" · ")
    }

    /// The devices a recovery brings in (`true`), then the ones here it would remove.
    pub fn changes<'a>(&'a self, pending: &'a PendingRecovery) -> Vec<(&'a Member, bool)> {
        let has = |list: &[Member], id: &str| list.iter().any(|member| member.device_id == id);
        pending
            .members
            .iter()
            .filter(|member| !has(&self.members, &member.device_id))
            .map(|member| (member, true))
            .chain(
                self.members
                    .iter()
                    .filter(|member| !has(&pending.members, &member.device_id))
                    .map(|member| (member, false)),
            )
            .collect()
    }
}

pub fn member_name(member: &Member, index: usize) -> String {
    if member.name.is_empty() {
        format!("设备 {}", index + 1)
    } else {
        member.name.clone()
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn effective_in(at: i64, now: i64) -> String {
    let hours = ((at - now).max(0) as u64).div_ceil(3_600_000).max(1);
    format!("{hours} 小时后生效")
}

fn local(at: i64) -> DateTime<Local> {
    Local.timestamp_millis_opt(at).single().unwrap_or_default()
}

pub fn hidden_done(at: i64, now: i64) -> String {
    let (date, today) = (local(at), local(now));
    let clock = date.format("%H:%M");
    let when = match (date.date_naive() - today.date_naive()).num_days() {
        0 => format!("今天 {clock}"),
        1 => format!("明天 {clock}"),
        2 => format!("后天 {clock}"),
        _ => format!("{} {clock}", date.format("%-m月%-d日")),
    };
    format!("已收起提醒。找回仍会在{when} 生效")
}

pub fn changed_on(at: i64) -> String {
    format!("{} 设置", local(at).format("%Y/%-m/%-d"))
}

/// The code a person matches between settings and a file name; never the key itself.
pub fn recovery_code(recovery_key: &str) -> String {
    let digest = Sha256::digest(hex::decode(recovery_key).unwrap_or_default());
    hex::encode_upper(&digest[..4])
}

pub fn recovery_file_name() -> String {
    format!("vibeface-recovery-{}.json", Local::now().format("%Y-%m-%d"))
}

const COMMON: [&str; 21] = [
    "password",
    "passw0rd",
    "p@ssw0rd",
    "iloveyou",
    "sunshine",
    "princess",
    "football",
    "baseball",
    "superman",
    "welcome",
    "letmein",
    "monkey",
    "dragon",
    "master",
    "admin",
    "qwerty",
    "abc123",
    "woaini",
    "woaini1314",
    "vibeface",
    "recovery",
];
const RUNS: [&str; 7] = [
    "abcdefghijklmnopqrstuvwxyz",
    "01234567890",
    "qwertyuiop",
    "asdfghjkl",
    "zxcvbnm",
    "1qaz2wsx3edc4rfv5tgb",
    "qazwsxedcrfvtgbyhn",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strength {
    Short,
    Common,
    Simple,
    Fair,
    Strong,
}

pub fn password_strength(password: &str) -> Strength {
    let length = password.chars().count();
    if length < 8 {
        return Strength::Short;
    }
    let lower = password.to_lowercase();
    let stem = lower.trim_end_matches(|c: char| !c.is_ascii_lowercase());
    let run = RUNS
        .iter()
        .any(|run| run.contains(&lower) || run.chars().rev().collect::<String>().contains(&lower));
    if COMMON.contains(&lower.as_str())
        || COMMON.contains(&stem)
        || password.chars().collect::<HashSet<_>>().len() <= 3
        || run
    {
        return Strength::Common;
    }
    let kinds = [
        password.chars().any(|c| c.is_ascii_alphabetic()),
        password.chars().any(|c| c.is_ascii_digit()),
        password.chars().any(|c| !c.is_ascii_alphanumeric()),
    ]
    .into_iter()
    .filter(|kind| *kind)
    .count();
    if length < 12 && kinds < 2 {
        Strength::Simple
    } else if length >= 16 || (kinds >= 2 && length >= 12) {
        Strength::Strong
    } else {
        Strength::Fair
    }
}

impl Strength {
    pub fn label(self) -> &'static str {
        match self {
            Self::Short => "太弱 · 至少 8 个字符",
            Self::Common => "太弱 · 太常见了，换一个",
            Self::Simple => "太弱 · 少于 12 个字符时，要混用字母、数字或符号",
            Self::Fair => "可用",
            Self::Strong => "较强",
        }
    }

    pub fn weak(self) -> bool {
        !matches!(self, Self::Fair | Self::Strong)
    }
}

/// Checks a rotation form in the same order as the web and the phone.
pub fn check_rotation(
    file: Option<&PathBuf>,
    old: &str,
    new: &str,
    again: &str,
) -> Result<(), &'static str> {
    let strength = password_strength(new);
    if !strength.weak() && new != again {
        return Err(MISMATCH);
    }
    if file.is_none() {
        return Err(PICK_FILE);
    }
    if old.is_empty() {
        return Err("还没输入旧密码。");
    }
    if new.len() > 1024 {
        return Err("恢复密码太长了。");
    }
    match strength {
        Strength::Short => Err("恢复密码至少 8 个字符。"),
        Strength::Common => Err("这个恢复密码太常见了，换一个。"),
        Strength::Simple => Err("恢复密码少于 12 个字符时，要混用字母、数字或符号。"),
        Strength::Fair | Strength::Strong => Ok(()),
    }
}

/// What a failed governance call means to the person.
pub fn failure_text(error: &str) -> String {
    const KNOWN: [(&str, &str); 13] = [
        (
            "wrong recovery password for pending",
            "密码不对。输入上次设置的新密码。",
        ),
        (
            "wrong recovery password",
            "打不开恢复文件。检查密码，并选下载时的那个文件。",
        ),
        (
            "not a recovery file",
            "这不是恢复文件。选名字以 vibeface-recovery 开头的文件。",
        ),
        (
            "recovery file is damaged",
            "这个恢复文件已损坏。选下载时的那个文件。",
        ),
        (
            "recovery file belongs to another",
            "这个恢复文件属于另一个网络。",
        ),
        (
            "newer recovery file replaced",
            "这个恢复文件已作废。改用最近一次下载的那份。",
        ),
        (
            "recovery backup already exists",
            "这个位置已有同名文件，换一个文件名。",
        ),
        (
            "publish private identity file",
            "这个位置存不了恢复文件，换一个文件夹。",
        ),
        (
            "recovery backup changed",
            "新恢复文件被改动过，放回原来那份后再继续。",
        ),
        (
            "no longer waiting",
            "没有正在等待的找回，可能已生效或已被拦下。",
        ),
        (
            "no recovery is waiting",
            "没有正在等待的找回，可能已生效或已被拦下。",
        ),
        (
            "this recovery removes this Node",
            "这次找回会移除你正连着的设备。换一台要保留的设备打开。",
        ),
        (
            "can no longer be stopped",
            "这次找回马上就要生效，来不及拦下了。",
        ),
    ];
    KNOWN
        .iter()
        .find(|(pattern, _)| error.contains(pattern))
        .map_or_else(|| error.to_owned(), |(_, text)| (*text).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, kind: IdentityKind, manage: bool) -> Member {
        Member {
            device_id: id.into(),
            kind,
            name: id.into(),
            manage,
        }
    }

    #[test]
    fn managers_remove_others_and_see_what_a_recovery_changes() {
        let me = member("me", IdentityKind::Client, true);
        let entry = member("entry", IdentityKind::Node, false);
        let phone = member("phone", IdentityKind::Client, true);
        let fresh = member("fresh", IdentityKind::Client, true);
        let pending = PendingRecovery {
            checkpoint: "c1".into(),
            effective_at_ms: 0,
            members: vec![entry.clone(), fresh.clone()],
        };
        let mut view = Governance {
            me: "me".into(),
            entry: "entry".into(),
            recovery_key: "k1".into(),
            members: vec![me.clone(), entry, phone],
            pending: Some(pending.clone()),
            ..Default::default()
        };
        assert!(!view.removable("me") && !view.removable("entry") && view.removable("phone"));
        assert_eq!(view.tags(&me), "客户端 · 管理设备 · 这台电脑");
        let changes: Vec<_> = view
            .changes(&pending)
            .into_iter()
            .map(|(m, added)| (m.device_id.as_str(), added))
            .collect();
        assert_eq!(changes, [("fresh", true), ("me", false), ("phone", false)]);
        assert!(view.reminder().is_some());
        view.reminders = Reminders {
            hidden: Some("c1".into()),
            leaked_key: Some("k1".into()),
        };
        assert!(view.reminder().is_none() && view.rotate_hint());
        view.recovery_key = "k2".into();
        assert!(!view.rotate_hint());
    }

    #[test]
    fn rotation_form_follows_the_shared_password_rules() {
        for (password, expected) in [
            ("a1b2", Strength::Short),
            ("Password123!", Strength::Common),
            ("98765432", Strength::Common),
            ("abababab", Strength::Common),
            ("kettlefish", Strength::Simple),
            ("kettle9fish", Strength::Fair),
            ("kettle9fishes", Strength::Strong),
        ] {
            assert_eq!(password_strength(password), expected, "{password}");
        }
        let file = PathBuf::from("/r.json");
        assert_eq!(
            check_rotation(None, "old", "kettle9fish", "x"),
            Err(MISMATCH)
        );
        assert_eq!(
            check_rotation(None, "old", "kettle9fish", "kettle9fish"),
            Err(PICK_FILE)
        );
        assert!(check_rotation(Some(&file), "", "kettle9fish", "kettle9fish").is_err());
        assert!(check_rotation(Some(&file), "old", "short", "short").is_err());
        assert!(check_rotation(Some(&file), "old", "kettle9fish", "kettle9fish").is_ok());
        assert_eq!(recovery_code(""), "E3B0C442");
        assert_eq!(effective_in(3_600_001, 0), "2 小时后生效");
    }
}
