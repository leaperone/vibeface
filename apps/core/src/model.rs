use crate::providers::Provider;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub use vibeface_bridge::failure::FailureKind;
use vibeface_protocol::workspace::{InputIntent, InputTarget, WorkspaceCommand};
pub use vibeface_protocol::workspace::{SubagentProgress, WorkSubagent};

pub type NetworkId = String;
pub type DeviceId = String;
pub type EventHash = String;
pub type ScopeId = String;
/// `{author: max_seq}`: the exact set of events a store holds, because every stored event's
/// `prev` and `deps` are stored too.
pub type VersionVector = BTreeMap<DeviceId, u64>;
pub const WIRE_VERSION: u32 = 1;
pub const MAX_EVENT_BYTES: usize = 1_048_576;
pub const MAX_BLOB_BYTES: usize = 64 * 1024 * 1024;

pub const MAX_ATTACHMENT_NAME_BYTES: usize = 255;

/// A file name as the web signs it: no path separators or control characters, at most
/// `MAX_ATTACHMENT_NAME_BYTES`, never empty.
pub fn valid_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ATTACHMENT_NAME_BYTES
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    /// Another bot of this network wrote to this one; only `BotMessaged` makes it.
    Bot,
}

/// How a coordination turn ended. Partial text of stopped or interrupted turns is kept.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatus {
    Completed,
    Stopped,
    Interrupted,
    Failed,
}

/// `Agent`: a turn on one of this device's providers that the Node watches, named by the
/// provider. `task`: work handed to a device's coordination Agent as a task turn.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(into = "String", try_from = "String")]
pub enum WorkKind {
    Agent(Provider),
    Task,
}

/// The model choice frozen by the Node that accepts a work. `None` means the provider's
/// intrinsic default, and is deliberately different from a request that was never resolved.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResolvedModel {
    pub provider: Provider,
    pub model: Option<String>,
}

impl From<WorkKind> for String {
    fn from(kind: WorkKind) -> String {
        match kind {
            WorkKind::Agent(provider) => provider.name().into(),
            WorkKind::Task => "task".into(),
        }
    }
}

impl TryFrom<String> for WorkKind {
    type Error = serde_json::Error;
    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name == "task" {
            return Ok(WorkKind::Task);
        }
        serde_json::from_value(serde_json::Value::String(name)).map(WorkKind::Agent)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkPhase {
    /// Accepted, and held back until another writer leaves its directory.
    Waiting,
    Started,
    Running,
    Interrupting,
    Finishing,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkOutcome {
    Completed,
    Failed,
    Interrupted,
    /// Never started; retrying with the same `work_id` is safe.
    Rejected,
    /// The real result cannot be proven; only the user or a later probe settles it.
    Unverified,
}

/// How soon the user should look at a triaged session.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Attention,
    Urgent,
}

/// Why the device that asked a question closed it unanswered.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// The request it held is gone, so no answer can reach it.
    RequestLost,
}

/// Scope of the user's choice of primary bot, the one that judges what comes in without an
/// owner. Its latest event by rank stands; nothing projects it.
pub const BOTS_SCOPE: &str = "bots";

/// The device, project and session a question is about.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub node: DeviceId,
    /// The provider running the session; `None` when the question is about `node`'s own
    /// settings, whose answer goes to `apply_provider_config`.
    pub agent: Option<crate::providers::Provider>,
    /// The provider's thread or session ID.
    pub session_id: String,
    pub cwd: String,
    /// One line: what the session said in the event this subject comes from. A session's
    /// attribution keeps the line from when it was claimed; later turns do not update it.
    pub summary: String,
    /// The request `node` holds until the question is answered: an App Server's, or one a
    /// session's hook, plugin or extension waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    Question,
    Approval,
    BrowserTakeover,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AttentionRequest {
    pub kind: AttentionKind,
    pub device_id: Option<DeviceId>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceRisk {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<QuestionAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub recommended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<ChoiceRisk>,
}

impl Choice {
    pub fn plain(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            action: None,
            description: None,
            recommended: false,
            risk: None,
        }
    }

    pub fn with_action(label: impl Into<String>, action: QuestionAction) -> Self {
        Self {
            label: label.into(),
            action: Some(action),
            description: None,
            recommended: false,
            risk: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuestionAction {
    AllowOnce,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct OpenWork {
    pub work_id: String,
    pub summary: String,
}

/// The user's device signature over an event body the connected Node writes on its behalf.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    pub device_id: DeviceId,
    pub signature: String,
}

pub const MAX_INSTRUCTIONS_BYTES: usize = 8192;
pub const MAX_SKILL_NAME_CHARS: usize = 64;
pub const MAX_SKILL_DESCRIPTION_BYTES: usize = 512;
pub const MAX_SKILL_BODY_BYTES: usize = 16 * 1024;
pub const MAX_SCHEDULE_NAME_CHARS: usize = 120;
pub const MAX_SCHEDULE_PROMPT_BYTES: usize = 8 * 1024;
/// Every 5 minutes up to every 4 weeks; a day is 1440 and a week 10080.
pub const SCHEDULE_MINUTES: std::ops::RangeInclusive<u32> = 5..=10080 * 4;
/// Repeating schedules and one-shot ones still ahead, per bot.
pub const MAX_ACTIVE_SCHEDULES: usize = 20;
/// A one-shot time is set at least this far ahead, and at most `ONCE_MAX_LEAD_MS`.
pub const ONCE_MIN_LEAD_MS: i64 = 60_000;
pub const ONCE_MAX_LEAD_MS: i64 = 366 * 24 * 60 * 60_000;
/// How many automatic wakes (reminders a bot sets itself, messages between bots, works a
/// work's result turn dispatches) may follow one message of the user.
pub const MAX_CHAIN_DEPTH: u8 = 4;
pub const MAX_MEMORY_CHARS: usize = 500;
pub const MAX_MEMORIES: usize = 50;
pub const MAX_BOT_MESSAGE_BYTES: usize = 4000;
/// A question a dispatched work asks its dispatcher, and a progress note it leaves.
pub const MAX_WORK_QUESTION_BYTES: usize = 2000;
pub const MAX_WORK_NOTE_CHARS: usize = 500;

/// A dispatched work's question to the bot that dispatched it. The ID is derived from the work
/// and the text, so asking the same thing again names the same question.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkQuestion {
    pub question_id: String,
    pub text: String,
}

impl WorkQuestion {
    pub fn id(work_id: &str, text: &str) -> String {
        format!(
            "wq-{}",
            crate::crypto::digest(&serde_json::to_vec(&(work_id, text)).expect("strings"))
        )
    }
}
pub const BOT_MESSAGES_PER_HOUR: usize = 10;
/// Bots one message of the user may have a bot create.
pub const BOTS_PER_TURN: usize = 3;
pub const MAX_MODEL_CHARS: usize = 256;
pub const MAX_BOT_SKILLS: usize = 200;

/// The shared skills a bot uses: `None` is every skill in the library, later ones included.
pub type SkillSet = Option<BTreeSet<String>>;

/// A bot's skill set before and after a change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SkillsEdit {
    pub before: SkillSet,
    pub after: SkillSet,
}

/// A face's outline; `packages/client/src/avatar/face.ts` draws it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outline {
    Round,
    Squircle,
    Drop,
    Bean,
    Cloud,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Eyes {
    Dot,
    Pill,
    Oval,
    Wide,
}

/// The OKLCH hues a face may take. 60 to 90 stays the waiting halo's amber.
pub const HUES: [u16; 12] = [20, 45, 100, 130, 155, 180, 205, 230, 255, 285, 315, 345];

/// One of `HUES`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "u16", into = "u16")]
pub struct Hue(u16);

impl TryFrom<u16> for Hue {
    type Error = String;
    fn try_from(value: u16) -> Result<Self, String> {
        if HUES.contains(&value) {
            Ok(Self(value))
        } else {
            Err(format!("hue is one of {HUES:?}"))
        }
    }
}

impl From<Hue> for u16 {
    fn from(hue: Hue) -> u16 {
        hue.0
    }
}

/// The face picked for a bot. Without one the face comes from the bot's ID, as do its eye
/// spacing and tilt either way.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Avatar {
    pub outline: Outline,
    pub eyes: Eyes,
    pub hue: Hue,
}

/// In `face.ts` order: the ID derivation indexes these.
const OUTLINES: [Outline; 5] = [
    Outline::Round,
    Outline::Squircle,
    Outline::Drop,
    Outline::Bean,
    Outline::Cloud,
];
const EYES: [Eyes; 4] = [Eyes::Dot, Eyes::Pill, Eyes::Oval, Eyes::Wide];

impl Avatar {
    /// The face `faceOf` in `face.ts` gives a bot that has none picked; the two must agree, as
    /// `packages/client/src/avatar/derived-faces.json` checks.
    pub fn derived(bot_id: &str) -> Self {
        let mut hash: u32 = 2_166_136_261;
        for c in bot_id.chars() {
            // `charCodeAt(0)` of each code point: the first UTF-16 unit.
            let unit = c.encode_utf16(&mut [0; 2])[0];
            hash = (hash ^ u32::from(unit)).wrapping_mul(16_777_619);
        }
        hash ^= hash >> 16;
        let more = scramble(hash, 7);
        Self {
            outline: OUTLINES[(hash >> 3) as usize % OUTLINES.len()],
            eyes: EYES[(more >> 4) as usize % EYES.len()],
            hue: Hue(HUES[hash as usize % HUES.len()]),
        }
    }
}

/// `unit` in `face.ts` before it divides by 2^32.
fn scramble(seed: u32, n: u32) -> u32 {
    let mut h = (seed ^ n.wrapping_mul(0x9e37_79b1)).wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

/// The face a bot shows, and whether one was picked rather than given by its ID.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct ShownAvatar {
    #[serde(flatten)]
    pub avatar: Avatar,
    pub picked: bool,
}

/// `None` is the face the bot's ID gives.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AvatarEdit {
    pub before: Option<Avatar>,
    pub after: Option<Avatar>,
}

/// One setting's value before and after a change; `before` is what the writer saw.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub before: String,
    pub after: String,
}

/// A bot's model on one provider, set from a device running that provider; an empty `after`
/// follows the device's default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelEdit {
    pub provider: Provider,
    pub before: String,
    pub after: String,
}

/// A bot's effort override on one provider; `None` follows the device's setting.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReasoningEffortEdit {
    pub provider: Provider,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// A bot's model per provider. The provider is device-local, so a device runs the entry of its
/// own provider or, without one, its default model.
pub type BotModels = BTreeMap<Provider, String>;

/// A saved workflow in the library every bot of the network shares.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
}

/// A turn its bot runs at `first_run_at_ms`, then every `every_minutes` when set: a routine
/// repeats, a reminder runs once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub name: String,
    pub prompt: String,
    pub first_run_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_minutes: Option<u32>,
    pub enabled: bool,
    /// Automatic wakes since the user's last message: 0 for what the user asked for, one more
    /// than the setting turn for a reminder the bot set itself.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub depth: u8,
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

/// The user's own signed message that started the turn a write stands on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Cause {
    pub conversation_id: ScopeId,
    pub message_id: String,
}

/// The bot that wrote to another one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Sender {
    pub conversation_id: ScopeId,
    pub name: String,
}

/// Where a memory came from. Agent writes are staged until the turn completes; user-controlled
/// values cannot be replaced by automatic writes.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOrigin {
    #[default]
    Agent,
    User,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutomaticMemoryOrigin {
    Agent,
}

impl From<AutomaticMemoryOrigin> for MemoryOrigin {
    fn from(_: AutomaticMemoryOrigin) -> Self {
        Self::Agent
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryVersion {
    pub revision: String,
    pub control_revision: u32,
    pub source_event_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryBase {
    pub epoch: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub version: Option<MemoryVersion>,
}

impl MemoryBase {
    pub fn absent() -> Self {
        Self {
            epoch: crate::config::DATA_EPOCH,
            version: None,
        }
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.epoch == crate::config::DATA_EPOCH,
            "unsupported memory epoch"
        );
        if let Some(version) = &self.version {
            for hash in [&version.revision, &version.source_event_hash] {
                vibeface_secure::membership::validate_hash(hash)?;
            }
        }
        Ok(())
    }

    pub fn next_control_revision(&self) -> anyhow::Result<u32> {
        self.version
            .as_ref()
            .map_or(0, |version| version.control_revision)
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("memory control revision overflow"))
    }

    pub fn same_version(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && match (&self.version, &other.version) {
                (None, None) => true,
                (Some(left), Some(right)) => {
                    left.revision == right.revision
                        && left.control_revision == right.control_revision
                }
                _ => false,
            }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryMetadata {
    pub epoch: u32,
    pub revision: String,
    pub control_revision: u32,
    pub source_event_hash: String,
    pub origin: MemoryOrigin,
    pub user_controlled: bool,
    pub essential: bool,
}

impl MemoryMetadata {
    pub fn base(&self) -> MemoryBase {
        MemoryBase {
            epoch: self.epoch,
            version: Some(MemoryVersion {
                revision: self.revision.clone(),
                control_revision: self.control_revision,
                source_event_hash: self.source_event_hash.clone(),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryState {
    pub memory_id: String,
    pub text: Option<String>,
    pub metadata: MemoryMetadata,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryControlStatus {
    Applied,
    AlreadyRecorded,
    Superseded,
    Conflict,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MemoryControlResult {
    pub state: MemoryControlStatus,
    pub operation_id: String,
    pub current: Option<MemoryState>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryReceipt {
    Recorded,
    Superseded,
    NotSeenHere,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MemoryStateResult {
    pub current: Option<MemoryState>,
    pub receipt: Option<MemoryReceipt>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MemorySyncConflict {
    pub memory_id: String,
    pub losing_revision: String,
    pub winning_revision: String,
    pub losing_event_hash: String,
    pub winning_event_hash: String,
    pub reason: MemorySyncConflictReason,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemorySyncConflictReason {
    UserProtected,
    ConcurrentAutomatic,
    ConcurrentUser,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct MemorySyncConflictPage {
    pub items: Vec<MemorySyncConflict>,
    pub has_more: bool,
}

/// What a chat turn changed about its bot. A `None` after removes the skill, schedule or
/// note.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BotChange {
    Profile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<Edit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<Edit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelEdit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_effort: Option<ReasoningEffortEdit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skills: Option<SkillsEdit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        avatar: Option<AvatarEdit>,
    },
    Skill {
        skill_id: String,
        before: Option<Skill>,
        after: Option<Skill>,
    },
    Schedule {
        schedule_id: String,
        before: Option<Schedule>,
        after: Option<Schedule>,
    },
    Memory {
        memory_id: String,
        before: Option<String>,
        after: Option<String>,
        base: MemoryBase,
        origin: AutomaticMemoryOrigin,
        essential: bool,
    },
}

fn validate_line(value: &str, what: &str, max_chars: usize) -> anyhow::Result<()> {
    anyhow::ensure!(
        !value.trim().is_empty()
            && value.chars().count() <= max_chars
            && !value.chars().any(char::is_control),
        "{what} must be one line of 1-{max_chars} characters"
    );
    Ok(())
}

pub fn validate_bot_name(name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control),
        "invalid Bot name"
    );
    Ok(())
}

/// Empty means the device's default model.
pub fn validate_model(model: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        model.trim() == model
            && model.chars().count() <= MAX_MODEL_CHARS
            && !model.chars().any(char::is_control),
        "a model is one line of at most {MAX_MODEL_CHARS} characters, or empty for the device's default"
    );
    Ok(())
}

pub fn validate_skill_set(skills: &SkillSet) -> anyhow::Result<()> {
    if let Some(skills) = skills {
        anyhow::ensure!(
            skills.len() <= MAX_BOT_SKILLS,
            "a bot uses at most {MAX_BOT_SKILLS} skills"
        );
        for skill in skills {
            vibeface_protocol::validate_id(skill).map_err(anyhow::Error::msg)?;
        }
    }
    Ok(())
}

pub fn validate_instructions(instructions: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        instructions.len() <= MAX_INSTRUCTIONS_BYTES,
        "Bot instructions must be at most {MAX_INSTRUCTIONS_BYTES} bytes"
    );
    refuse_secret(instructions)
}

/// Bot settings sync to every device, so they never hold a credential.
fn refuse_secret(text: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !looks_secret(text),
        "this looks like a credential; keys, tokens and passwords are never kept in bot settings"
    );
    Ok(())
}

impl Skill {
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_line(&self.name, "a skill name", MAX_SKILL_NAME_CHARS)?;
        anyhow::ensure!(
            self.description.len() <= MAX_SKILL_DESCRIPTION_BYTES,
            "a skill description must be at most {MAX_SKILL_DESCRIPTION_BYTES} bytes"
        );
        anyhow::ensure!(
            !self.body.trim().is_empty() && self.body.len() <= MAX_SKILL_BODY_BYTES,
            "a skill body must be 1-{MAX_SKILL_BODY_BYTES} bytes"
        );
        refuse_secret(&self.description)?;
        refuse_secret(&self.body)
    }
}

impl Schedule {
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_line(&self.name, "a schedule name", MAX_SCHEDULE_NAME_CHARS)?;
        anyhow::ensure!(
            !self.prompt.trim().is_empty() && self.prompt.len() <= MAX_SCHEDULE_PROMPT_BYTES,
            "a schedule prompt must be 1-{MAX_SCHEDULE_PROMPT_BYTES} bytes"
        );
        anyhow::ensure!(
            self.first_run_at_ms >= 0,
            "first_run_at_ms must be a Unix time in milliseconds"
        );
        if let Some(every) = self.every_minutes {
            anyhow::ensure!(
                SCHEDULE_MINUTES.contains(&every),
                "every_minutes must be between {} and {}",
                SCHEDULE_MINUTES.start(),
                SCHEDULE_MINUTES.end()
            );
        }
        anyhow::ensure!(
            self.depth <= MAX_CHAIN_DEPTH,
            "at most {MAX_CHAIN_DEPTH} automatic wakes may follow the user's message"
        );
        refuse_secret(&self.prompt)
    }
}

/// A note a bot keeps across turns: short, and never a credential.
pub fn validate_memory(text: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !text.trim().is_empty() && text.chars().count() <= MAX_MEMORY_CHARS,
        "a note must be 1-{MAX_MEMORY_CHARS} characters"
    );
    anyhow::ensure!(
        !looks_secret(text),
        "this looks like a credential; keys, tokens and passwords are never remembered"
    );
    Ok(())
}

pub use vibeface_bridge::looks_secret;

impl BotChange {
    /// Every change sets something new; a removal needs something to remove.
    pub fn validate(&self) -> anyhow::Result<()> {
        let id = |value: &str| vibeface_protocol::validate_id(value).map_err(anyhow::Error::msg);
        match self {
            Self::Profile {
                name,
                instructions,
                model,
                reasoning_effort,
                skills,
                avatar,
            } => {
                anyhow::ensure!(
                    name.is_some()
                        || instructions.is_some()
                        || model.is_some()
                        || reasoning_effort.is_some()
                        || skills.is_some()
                        || avatar.is_some(),
                    "a profile change names a field"
                );
                if let Some(avatar) = avatar {
                    anyhow::ensure!(avatar.before != avatar.after, "the face is unchanged");
                }
                if let Some(model) = model {
                    validate_model(&model.after)?;
                    anyhow::ensure!(model.before != model.after, "the model is unchanged");
                }
                if let Some(edit) = reasoning_effort {
                    edit.provider
                        .validate_reasoning_effort(edit.before.as_deref())?;
                    edit.provider
                        .validate_reasoning_effort(edit.after.as_deref())?;
                    anyhow::ensure!(
                        edit.before != edit.after,
                        "the reasoning effort is unchanged"
                    );
                }
                if let Some(skills) = skills {
                    validate_skill_set(&skills.after)?;
                    anyhow::ensure!(skills.before != skills.after, "the skills are unchanged");
                }
                if let Some(name) = name {
                    validate_bot_name(&name.after)?;
                    anyhow::ensure!(name.before != name.after, "the name is unchanged");
                }
                if let Some(instructions) = instructions {
                    validate_instructions(&instructions.after)?;
                    anyhow::ensure!(
                        instructions.before != instructions.after,
                        "the instructions are unchanged"
                    );
                }
            }
            Self::Skill {
                skill_id,
                before,
                after,
            } => {
                id(skill_id)?;
                anyhow::ensure!(
                    (before.is_some() || after.is_some()) && before != after,
                    "the skill is unchanged"
                );
                after.as_ref().map(Skill::validate).transpose()?;
            }
            Self::Schedule {
                schedule_id,
                before,
                after,
            } => {
                id(schedule_id)?;
                anyhow::ensure!(
                    (before.is_some() || after.is_some()) && before != after,
                    "the schedule is unchanged"
                );
                after.as_ref().map(Schedule::validate).transpose()?;
            }
            Self::Memory {
                memory_id,
                before,
                after,
                base,
                ..
            } => {
                id(memory_id)?;
                base.validate()?;
                anyhow::ensure!(
                    base.version.is_some() || before.is_none(),
                    "a memory update needs a base"
                );
                anyhow::ensure!(
                    after.is_some() || base.version.is_some(),
                    "a memory deletion needs a base"
                );
                anyhow::ensure!(
                    (before.is_some() || after.is_some()) && before != after,
                    "the note is unchanged"
                );
                after.as_deref().map(validate_memory).transpose()?;
            }
        }
        Ok(())
    }
}

/// The `client_id` of an ack that closes a failed work in 待处理; see `NotificationAcked`.
pub const INBOX_CLIENT: &str = "inbox";
/// List-only question receipts are separate from failed-work acknowledgements.
pub const QUESTION_INBOX_CLIENT: &str = "inbox-question";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventBody {
    ConversationCreated {
        title: String,
    },
    /// The user's choice of scheduling Node; the highest epoch wins, ties pick the smaller request key.
    /// A bot another bot creates gets its first owner through the user's message `cause`.
    ConversationOwner {
        scheduler_node: DeviceId,
        epoch: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<Cause>,
    },
    /// Signed by the user on the web, or written in a bot's turn the user's message `cause`
    /// started, with that message among its parents.
    BotCreated {
        bot_id: String,
        name: String,
        instructions: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<BotProject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<Cause>,
    },
    /// `report_results` and `attachments` belong to user messages; `in_reply_to` and `status` to
    /// bot replies. `attachments` names the event's blobs so the user's signature covers them.
    MessagePosted {
        message_id: String,
        role: Role,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report_results: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        in_reply_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<ReplyStatus>,
        /// Why a failed or interrupted reply ended; clients word it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<FailureKind>,
        /// A user message answering this question; its `message_id` is `a-<question_id>`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    InputPosted {
        message_id: String,
        target: InputTarget,
        intent: InputIntent,
        sequence: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report_results: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quotes: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    WorkspaceCommanded {
        command_id: String,
        command: WorkspaceCommand,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        acting_assignment: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<Cause>,
    },
    /// Written by the target Node when it accepts the work, so no progress precedes it.
    WorkDispatched {
        work_id: String,
        trigger: String,
        dispatcher: DeviceId,
        call_ref: String,
        kind: WorkKind,
        /// The dispatcher's optional model override. The target never treats this as resolved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// The target's frozen provider/model choice.
        resolved: ResolvedModel,
        cwd: String,
        /// A short line for the user; `prompt` is what the work gets.
        title: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continues: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        /// An existing App Server thread the prompt went into.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        /// Set when `cwd` is in a checkout the target made for this work alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        isolation: Option<WorkIsolation>,
    },
    WorkProgress {
        work_id: String,
        phase: WorkPhase,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<SubagentProgress>,
        /// What the work's own agent asked the bot that dispatched it; a `work_question` turn
        /// finds this event by the question's ID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<WorkQuestion>,
    },
    /// Written by the target, including `unverified`. The user settles an unknown result through
    /// any entry Node, signed; the causal owner may also record it as `unverified`.
    WorkFinished {
        work_id: String,
        outcome: WorkOutcome,
        result_text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_reason: Option<String>,
        /// The kind of execution failure that ended it, when one did; clients word it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<FailureKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    /// A client read the notification. With `client_id` [`INBOX_CLIENT`], `notification_id`
    /// names a failed work or refused dispatch the user closed in 待处理 for every device.
    NotificationAcked {
        notification_id: String,
        client_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    /// In the conversation of the bot that owns the session. Its one answer is the user
    /// message `a-<question_id>`.
    QuestionAsked {
        question_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<InputTarget>,
        attention: AttentionRequest,
        severity: Severity,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<Choice>,
        about: Subject,
    },
    /// Written by the device that asked, in the question's conversation, once nothing can act
    /// on an answer. An answer that stands keeps the question answered, whichever came first.
    QuestionClosed {
        question_id: String,
        reason: CloseReason,
    },
    /// Written by the device running the session, in the conversation of the bot that owns
    /// it from now on: the primary bot when the session shows up without an owner, its bot
    /// deleted included, or the bot its owner hands it to. The latest by rank stands.
    SessionAttributed {
        node: DeviceId,
        agent: crate::providers::Provider,
        session_id: String,
        cwd: String,
        /// What the session last said when it first came to a bot; a hand-over keeps it.
        summary: String,
    },
    /// Written by the device running the session, in its owner's conversation: that bot stopped
    /// following it, and its events are dropped until it is handed to a bot again or that bot
    /// is deleted.
    SessionMuted {
        node: DeviceId,
        session_id: String,
    },
    /// In `BOTS_SCOPE`: the user makes this conversation's bot the primary one.
    PrimaryBotSet {
        conversation_id: ScopeId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    /// Written by the owner in a turn the user's message `cause` started; that message is one
    /// of its parents. A bot may change another bot, so the cause may sit in another
    /// conversation. Only a new one-shot schedule, a reminder the bot sets itself in
    /// another turn, has no `cause`. `change_id` derives from the turn and the tool's `call_ref`.
    BotChanged {
        change_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<Cause>,
        change: BotChange,
    },
    /// In the deleted bot's conversation: signed by the user on the web, or written in another
    /// bot's turn the user's message `cause` started, with that message among its parents.
    /// Nothing brings the bot back.
    BotDeleted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<Cause>,
    },
    /// In the bot's conversation: the user picks its face from the web, or `None` for the one
    /// its ID gives. It and a chat change of the face win by rank alike. `version` is the face's
    /// version the user saw, `None` before any change; the signature covers it, so a request
    /// replayed after the face moved on cannot be pointed at the new version.
    BotAvatarSet {
        version: Option<String>,
        avatar: Option<Avatar>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    /// In the bot's conversation: the user moves its project folder, or clears it, from the web.
    BotProjectSet {
        project: Option<BotProject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    /// The user pauses, resumes or deletes a schedule of this conversation from the web.
    ScheduleControlled {
        schedule_id: String,
        action: ScheduleAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    MemoryControlled {
        memory_id: String,
        base: MemoryBase,
        after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<Attestation>,
    },
    /// Written only by the owner when it takes a schedule's due time, whether it runs or skips
    /// it as too late; no Node takes a time someone already claimed. Of concurrent claims the
    /// highest `owner_epoch` wins, ties pick the smaller author.
    ScheduleRunClaimed {
        schedule_id: String,
        slot_ms: i64,
        owner_epoch: u64,
    },
    /// Written by the Node that steered user message `message_id` into its bot's running reply
    /// `reply`, once that reply completed with it: the message needs no reply of its own.
    MessageSteered {
        message_id: String,
        reply: String,
    },
    /// In the receiving bot's conversation, written by the sender's scheduling Node.
    /// `message_id` derives from the sending turn and the tool's `call_ref`. `reply_to` is the
    /// message of this conversation's bot, stored in the sender's conversation, that it answers.
    BotMessaged {
        message_id: String,
        from: Sender,
        text: String,
        hops: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        /// The trigger of the sending bot's turn that wrote it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<String>,
    },
    /// Deterministic excerpts recorded by the owner at Store settlement; covered events stay stored.
    ContextCheckpoint {
        covers: VersionVector,
        summary: String,
        /// Excerpts of the newest user messages it covers; history, not instructions to keep.
        recent_user_requests: Vec<String>,
        open_work: Vec<OpenWork>,
        decisions: Vec<String>,
    },
}

impl EventBody {
    /// This Node's write with every credential it knows blanked, so no key reaches the shared
    /// record. A write the user signed is theirs and stays as signed.
    pub fn without_credentials(self) -> anyhow::Result<Self> {
        if self.attestation().is_some() {
            return Ok(self);
        }
        let mut value = serde_json::to_value(&self)?;
        if !crate::logging::blank_credentials_in(&mut value) {
            return Ok(self);
        }
        Ok(serde_json::from_value(value)?)
    }
    /// Present on writes that need the user's own device signature; see `crypto::validate_event_shape`.
    pub fn attestation(&self) -> Option<&Attestation> {
        match self {
            Self::InputPosted { attestation, .. }
            | Self::WorkspaceCommanded { attestation, .. }
            | Self::ConversationOwner { attestation, .. }
            | Self::BotCreated { attestation, .. }
            | Self::BotDeleted { attestation, .. }
            | Self::MessagePosted { attestation, .. }
            | Self::WorkFinished { attestation, .. }
            | Self::NotificationAcked { attestation, .. }
            | Self::PrimaryBotSet { attestation, .. }
            | Self::BotProjectSet { attestation, .. }
            | Self::BotAvatarSet { attestation, .. }
            | Self::ScheduleControlled { attestation, .. }
            | Self::MemoryControlled { attestation, .. } => attestation.as_ref(),
            _ => None,
        }
    }
    /// The event's type tag, stored beside it so reads by type use an index.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ConversationCreated { .. } => "conversation_created",
            Self::ConversationOwner { .. } => "conversation_owner",
            Self::BotCreated { .. } => "bot_created",
            Self::MessagePosted { .. } => "message_posted",
            Self::InputPosted { .. } => "input_posted",
            Self::WorkspaceCommanded { .. } => "workspace_commanded",
            Self::WorkDispatched { .. } => "work_dispatched",
            Self::WorkProgress { .. } => "work_progress",
            Self::WorkFinished { .. } => "work_finished",
            Self::NotificationAcked { .. } => "notification_acked",
            Self::QuestionAsked { .. } => "question_asked",
            Self::QuestionClosed { .. } => "question_closed",
            Self::SessionAttributed { .. } => "session_attributed",
            Self::SessionMuted { .. } => "session_muted",
            Self::PrimaryBotSet { .. } => "primary_bot_set",
            Self::BotProjectSet { .. } => "bot_project_set",
            Self::BotAvatarSet { .. } => "bot_avatar_set",
            Self::BotChanged { .. } => "bot_changed",
            Self::BotDeleted { .. } => "bot_deleted",
            Self::ScheduleControlled { .. } => "schedule_controlled",
            Self::MemoryControlled { .. } => "memory_controlled",
            Self::ScheduleRunClaimed { .. } => "schedule_run_claimed",
            Self::MessageSteered { .. } => "message_steered",
            Self::BotMessaged { .. } => "bot_messaged",
            Self::ContextCheckpoint { .. } => "context_checkpoint",
        }
    }
    /// The message, work or question the event is about; a turn finds its trigger by it.
    pub fn subject(&self) -> Option<&str> {
        match self {
            Self::MessagePosted { message_id, .. }
            | Self::InputPosted { message_id, .. }
            | Self::BotMessaged { message_id, .. } => Some(message_id),
            Self::WorkspaceCommanded { command_id, .. } => Some(command_id),
            Self::QuestionAsked { question_id, .. } => Some(question_id),
            Self::WorkProgress {
                question: Some(question),
                ..
            } => Some(&question.question_id),
            Self::MemoryControlled { memory_id, .. }
            | Self::BotChanged {
                change: BotChange::Memory { memory_id, .. },
                ..
            } => Some(memory_id),
            body => body.work_id(),
        }
    }
    pub fn work_id(&self) -> Option<&str> {
        match self {
            Self::WorkDispatched { work_id, .. }
            | Self::WorkProgress { work_id, .. }
            | Self::WorkFinished { work_id, .. } => Some(work_id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub version: u32,
    pub network_id: NetworkId,
    pub author: DeviceId,
    pub seq: u64,
    pub prev: Option<EventHash>,
    pub deps: Vec<EventHash>,
    pub scope_id: ScopeId,
    pub created_at_ms: i64,
    pub body: EventBody,
    pub blobs: Vec<BlobRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignedEvent {
    pub hash: EventHash,
    pub canonical_body: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HashedEvent {
    pub hash: EventHash,
    #[serde(flatten)]
    pub event: Event,
}

/// A conversation's events up to `basis`, in the deterministic linear order shared by prompts and UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Context {
    pub network_id: NetworkId,
    pub scope_id: ScopeId,
    pub basis: VersionVector,
    pub events: Vec<HashedEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BotProject {
    pub target_node: DeviceId,
    pub cwd: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BotCreateSpec {
    pub bot_id: String,
    pub conversation_id: ScopeId,
    pub name: String,
    pub instructions: String,
    pub project: Option<BotProject>,
    pub attestation: Attestation,
    pub owner: FirstOwner,
}

/// The user's signed choice of a new conversation's first scheduling Node. Any entry can write
/// it, so a retry through another entry keeps the same owner.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirstOwner {
    pub scheduler_node: DeviceId,
    pub attestation: Attestation,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Bot {
    pub bot_id: String,
    pub conversation_id: ScopeId,
    pub name: String,
    pub instructions: String,
    pub project: Option<BotProject>,
    pub models: BotModels,
    pub reasoning_efforts: BTreeMap<Provider, String>,
    pub skills: SkillSet,
    pub avatar: Option<Avatar>,
    /// The start of the hash of the event that last set the face, `None` before any change.
    pub avatar_version: Option<String>,
    pub event_hash: EventHash,
}

impl Bot {
    /// The model this bot runs on `provider`; `None` follows the device's default.
    pub fn model(&self, provider: Provider) -> Option<&str> {
        self.models.get(&provider).map(String::as_str)
    }

    pub fn reasoning_effort(&self, provider: Provider) -> Option<&str> {
        self.reasoning_efforts.get(&provider).map(String::as_str)
    }

    pub fn shown_avatar(&self) -> ShownAvatar {
        ShownAvatar {
            avatar: self.avatar.unwrap_or_else(|| Avatar::derived(&self.bot_id)),
            picked: self.avatar.is_some(),
        }
    }
}

/// The earliest `BotChanged` of one `change_id`; the chat shows it as a card.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChangeRecord {
    pub change_id: String,
    /// The bot it changed; another bot's turn may have made it.
    pub conversation_id: ScopeId,
    pub cause: Option<Cause>,
    pub event_hash: EventHash,
    pub created_at_ms: i64,
    pub change: BotChange,
}

/// Output only: `flatten` cannot read back a `deny_unknown_fields` struct.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SkillEntry {
    pub skill_id: String,
    #[serde(flatten)]
    pub skill: Skill,
}

/// A schedule that is not removed, with its current pause state. `changed_at_ms` is when its
/// definition or its pause state was first stored on this Node, whichever is later.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ScheduleEntry {
    pub schedule_id: String,
    pub conversation_id: ScopeId,
    #[serde(flatten)]
    pub schedule: Schedule,
    pub changed_at_ms: i64,
}

/// A note one bot keeps.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MemoryEntry {
    pub memory_id: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Conversation {
    pub conversation_id: ScopeId,
    pub title: String,
    pub owner: Option<DeviceId>,
    pub owner_epoch: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub message_id: String,
    pub target: Option<InputTarget>,
    pub role: Role,
    pub text: String,
    pub event_hash: EventHash,
    pub author: DeviceId,
    pub created_at_ms: i64,
    pub in_reply_to: Option<String>,
    pub status: Option<ReplyStatus>,
    pub failure: Option<FailureKind>,
    pub report_results: Option<bool>,
    /// The question this user message answers.
    pub answers: Option<String>,
    /// The bot a bot message came from.
    pub sender: Option<Sender>,
    pub attachments: Vec<Attachment>,
    /// Its place in the conversation's shared order; clients merge pushed messages by it.
    pub rank: String,
    /// The earlier message of this conversation this one replies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quotes: Option<String>,
    /// An excerpt of the quoted message; absent when this device does not have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted: Option<QuotedMessage>,
}
/// The start of a quoted message, shown above the reply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QuotedMessage {
    pub role: Role,
    pub text: String,
}
/// Derived from the event that raised it; its ID is that event's hash.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notification {
    pub notification_id: String,
    pub conversation_id: ScopeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<InputTarget>,
    /// The original message or `question:<id>` within its target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    pub kind: String,
    pub text: String,
}
/// A checkout the target Node made so a work shares no directory with another writer. The Node
/// never merges or removes it; the dispatching bot reviews `branch`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkIsolation {
    /// A git worktree at `worktree` on the new branch `branch`, made from the HEAD of the
    /// repository that holds `source`, the directory the work was dispatched for.
    Worktree {
        source: String,
        worktree: String,
        branch: String,
    },
}

/// DAG projection of one `work_id`; the target Node's local state machine is the authority.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkProjection {
    pub work_id: String,
    pub conversation_id: ScopeId,
    pub target_node: DeviceId,
    pub trigger: String,
    pub dispatcher: DeviceId,
    pub kind: WorkKind,
    pub cwd: String,
    pub title: String,
    pub prompt: String,
    pub call_ref: String,
    pub model: Option<String>,
    pub resolved: ResolvedModel,
    pub continues: Option<String>,
    pub parent: Option<String>,
    /// The existing thread a send went into; `thread_id` is the thread the work runs in.
    pub thread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<WorkIsolation>,
    pub phase: Option<WorkPhase>,
    pub summary: String,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    pub outcome: Option<WorkOutcome>,
    pub result_text: String,
    pub failure_reason: Option<String>,
    pub failure: Option<FailureKind>,
    pub state: WorkStatus,
    /// When the target took it and, for a result the target reported, when it ended; the target's clock.
    pub dispatched_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
}

/// Where a work stands, as every device reads it from the DAG.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkStatus {
    Accepted,
    Running,
    Interrupting,
    Finished,
    Unverified,
}

/// Execution-process liveness, strictly separated from business settlement (`Settled`).
///
/// Silence, timeouts, or user business settlement never prove that an underlying worker process
/// exited; only a proven exit (`Destroyed`) allows releasing exclusive local resources or removing
/// an isolated worktree.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProcessLiveness {
    /// Process or turn is still queued, starting, running, or interrupting.
    Live,
    /// Session turn ended cleanly but remains dormant/resumable until destroyed.
    Ended,
    /// Process exit has been observed and confirmed; resources may be released safely.
    Destroyed,
    /// Liveness could not be proven (disconnect, timeout, missing handle, or unverified exit).
    Unverified,
}

impl WorkOutcome {
    /// Returns true only when this outcome proves the execution ended concretely, never for `Unverified`.
    pub fn is_provably_destroyed(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Interrupted | Self::Rejected
        )
    }
}

impl WorkStatus {
    pub fn of(kind: WorkKind, phase: Option<WorkPhase>, outcome: Option<WorkOutcome>) -> Self {
        match (outcome, phase) {
            (Some(WorkOutcome::Unverified), _) => Self::Unverified,
            (Some(_), _) => Self::Finished,
            (None, _) if kind == WorkKind::Task => Self::Running,
            (None, Some(WorkPhase::Interrupting)) => Self::Interrupting,
            (None, None | Some(WorkPhase::Waiting)) => Self::Accepted,
            (None, Some(_)) => Self::Running,
        }
    }
}

/// Per-event result of ingest; a batch never aborts on one bad event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum IngestStatus {
    Accepted,
    Duplicate,
    Pending,
    Conflict,
    Rejected(String),
}

pub use vibeface_protocol::workspace::{Attachment, BlobRef, ScheduleAction};
