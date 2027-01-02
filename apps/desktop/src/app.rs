//! Vibeface Desktop (GPUI) shell: persistent Shared Bots chat (default route) with per-Bot
//! opt-in local HTTPS direct fallback (memory-only API key, scoped continuity, reconnect import),
//! standalone Tickets Studio, Devices & Nodes, and Local Node Settings.
use crate::{
    host,
    theme::{self, Palette},
    ui::{ChatTarget, DesktopState, DirectFallbackMode, FrozenWritePayload, Route, WriteKey},
    views::{
        backend::{Command, Event, WriteQueue},
        bots_state::{
            ChatWorkResolution, DEFAULT_AGENT, DraftStore, apply_agent_change, apply_node_change,
            bot_profile_has_unsubmitted_edits, build_authorized_automate_send,
            build_bot_create_request, build_bot_decide_request, build_bot_update_request,
            build_proposal_ticket_draft, build_ticket_create_request, build_ticket_draft,
            can_retry_ticket, latest_bot_profile, normalize_optional,
            proposal_has_unsubmitted_edits, resolve_chat_work_action, resolve_ticket_target,
            submit_key, validate_https_endpoint,
        },
    },
    widgets::markdown::Markdown,
};
use gpui_kit::{
    component::{
        Disableable, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState, TextareaState},
    },
    *,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use vibeface_client::{
    BotDecideRequest, BotDecision, BotIntent, BotProfile, BotSendRequest, BotWork, ProposalState,
    TicketDetail, TicketDraft,
};

pub(crate) struct ProposalInputs {
    pub title: Entity<InputState>,
    pub agent: String,
    pub model: Entity<InputState>,
    pub target_node: Entity<InputState>,
    pub last_target_node: Option<String>,
    pub cwd: Entity<InputState>,
    pub prompt: Entity<TextareaState>,
    pub depends_on: Vec<usize>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BotEditorMode {
    Closed,
    Create,
    Edit {
        bot_id: String,
        base_revision: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetryConfirmation {
    pub source_ticket_id: String,
    pub agent: String,
}

pub struct Desktop {
    pub tx: mpsc::UnboundedSender<Command>,
    queued_writes: WriteQueue,
    pub(crate) manage_join: Option<(String, String)>,
    pub(crate) governance: crate::views::governance_view::GovernanceUi,
    events: mpsc::UnboundedReceiver<Event>,
    snapshots: watch::Receiver<Arc<DesktopState>>,
    pub(crate) state: Arc<DesktopState>,
    observed_network_generation: u64,
    observed_network_scope: String,
    pub(crate) route: Route,
    pub(crate) chat_target: Option<ChatTarget>,
    dark: bool,
    pub notice: Option<String>,
    pub notice_is_error: bool,
    pub notifications: Rc<RefCell<host::platform::Notifications>>,

    // Chat composer & isolated drafts
    pub(crate) composer: Entity<TextareaState>,
    _composer_events: Subscription,
    pub(crate) drafts: DraftStore,
    sync_composer_from_draft: bool,

    // Bot create / edit form
    pub(crate) bot_editor_mode: BotEditorMode,
    pub(crate) bot_name_input: Entity<InputState>,
    pub(crate) bot_project_input: Entity<InputState>,
    pub(crate) bot_instructions_input: Entity<TextareaState>,
    pub(crate) bot_memory_input: Entity<TextareaState>,
    pub(crate) bot_agent_choice: String,
    pub(crate) bot_model_input: Entity<InputState>,
    pub(crate) bot_cwd_input: Entity<InputState>,
    pub(crate) bot_target_node_input: Entity<InputState>,
    pub(crate) bot_last_target_node: Option<String>,
    _bot_form_events: Vec<Subscription>,
    pub(crate) bot_form_error: Option<String>,

    // Explicit opt-in authorization for `BotWork::Automate { revision }` on `BotIntent::Ticket`.
    // Never enabled automatically; bound to `(bot_id, profile_revision)` and cleared on submit/switch.
    pub(crate) automate_authorized: Option<(String, String)>,

    // Per-Bot opt-in local HTTPS direct fallback panel (API key memory-only, never persisted)
    pub(crate) local_config_open: bool,
    pub(crate) local_config_bot_id: Option<String>,
    pub(crate) local_base_url_input: Entity<InputState>,
    pub(crate) local_model_input: Entity<InputState>,
    pub(crate) local_api_key_input: Entity<InputState>,
    pub(crate) local_fallback_mode: DirectFallbackMode,
    pub(crate) local_config_error: Option<String>,
    pending_local_key_clear: bool,

    // Per-proposal real editable GPUI inputs (created once per proposal_id)
    pub(crate) proposal_inputs: BTreeMap<String, ProposalInputs>,
    pub(crate) proposal_errors: BTreeMap<String, String>,

    // Direct ticket creation form (works even with no Bot)
    pub(crate) ticket_create_open: bool,
    pub(crate) ticket_title_input: Entity<InputState>,
    pub(crate) ticket_agent_choice: String,
    pub(crate) ticket_model_input: Entity<InputState>,
    pub(crate) ticket_target_node_input: Entity<InputState>,
    pub(crate) ticket_last_target_node: Option<String>,
    _ticket_target_events: Subscription,
    pub(crate) ticket_cwd_input: Entity<InputState>,
    pub(crate) ticket_prompt_input: Entity<TextareaState>,
    pub(crate) ticket_form_error: Option<String>,
    pending_ticket_form_clear: bool,

    // Explicit retry confirmation form (terminal tickets only)
    pub(crate) retry_confirmation: Option<RetryConfirmation>,
    pub(crate) pending_retry_fetch_ticket_id: Option<String>,
    pub(crate) retry_title_input: Entity<InputState>,
    pub(crate) retry_model_input: Entity<InputState>,
    pub(crate) retry_target_node_input: Entity<InputState>,
    pub(crate) retry_last_target_node: Option<String>,
    _retry_target_events: Subscription,
    pub(crate) retry_cwd_input: Entity<InputState>,
    pub(crate) retry_prompt_input: Entity<TextareaState>,
    pub(crate) retry_form_error: Option<String>,
    pending_retry_seed: Option<TicketDetail>,

    // Devices node roots input
    pub(crate) node_roots_input: Entity<InputState>,
    pub(crate) node_roots_target: Option<String>,

    // Sanitized Markdown cache for assistant messages
    pub(crate) markdown_cache: HashMap<String, (String, Markdown)>,
}

impl Desktop {
    pub fn new(
        tx: mpsc::UnboundedSender<Command>,
        events: mpsc::UnboundedReceiver<Event>,
        snapshots: watch::Receiver<Arc<DesktopState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        theme::apply(dark, window, cx);
        let state = snapshots.borrow().clone();
        let observed_network_generation = state.network_generation;
        let observed_network_scope = state.network_scope_key();

        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("输入消息，Enter 发送，Shift+Enter 换行…")
                .submit_on_enter(true)
        });
        let composer_events = cx.subscribe(&composer, |this, _, event, cx| match event {
            InputEvent::Change => {
                if let Some(target) = this.effective_chat_target() {
                    let locked = matches!(&target, ChatTarget::Bot(bot_id)
                        if this.state.writes.get(&WriteKey::BotSend(bot_id.clone())).is_some_and(|w| w.is_locked()));
                    if !locked {
                        let text = this.composer.read(cx).value().to_string();
                        let scope = this.state.network_scope_key();
                        if this.drafts.text(&scope, &target).trim().is_empty() {
                            let ChatTarget::Bot(id) = &target;
                            this.drafts.set_destination(&scope, id, this.state.direct_destination(id).cloned());
                        }
                        this.drafts.set_text(&scope, &target, text);
                    }
                }
                cx.notify();
            }
            InputEvent::PressEnter { secondary, shift }
                if submit_key(*shift, *secondary, false) =>
            {
                this.submit_composer(BotIntent::Chat, cx);
            }
            _ => {}
        });

        let mut single_input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let bot_name_input = single_input("例如：发布助手 / 后端排障 Bot");
        let bot_project_input = single_input("所属项目或工作背景（可选）");
        let bot_model_input = single_input("默认模型名称（留空使用代理默认）");
        let bot_cwd_input = single_input("默认工作目录绝对路径（可选）");
        let bot_target_node_input = single_input("默认目标节点 ID（留空使用当前连接节点）");
        let local_base_url_input = single_input("https://api.openai.com/v1");
        let local_model_input = single_input("gpt-4.1-mini");
        let ticket_title_input = single_input("工单标题（必填）");
        let ticket_model_input = single_input("模型名称（可选）");
        let ticket_target_node_input = single_input("目标节点 ID（留空使用当前连接节点）");
        let ticket_cwd_input = single_input("工作目录绝对路径（必填）");
        let retry_title_input = single_input("新工单标题（必填）");
        let retry_model_input = single_input("模型名称（可选）");
        let retry_target_node_input = single_input("目标节点 ID（留空使用当前连接节点）");
        let retry_cwd_input = single_input("工作目录绝对路径（必填）");
        let node_roots_input = single_input("允许目录（多个路径用逗号或换行分隔）");

        let bot_instructions_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("描述 Bot 的职责、边界与偏好（可选）")
        });
        let bot_memory_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("跨对话保留的长期记忆（不含密钥，可选）")
        });
        let bot_form_events = vec![
            cx.subscribe(&bot_name_input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&bot_project_input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&bot_instructions_input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&bot_memory_input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&bot_model_input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&bot_cwd_input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&bot_target_node_input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];

        let local_api_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("API Key（仅本次使用）")
                .masked(true)
        });

        let ticket_target_events = cx.subscribe(&ticket_target_node_input, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let ticket_prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("输入清晰可执行的任务提示词（必填）")
        });

        let retry_target_events = cx.subscribe(&retry_target_node_input, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let retry_prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("审核或调整重试任务提示词（必填）")
        });

        let _ = tx.send(Command::Refresh);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let ok = this.update(cx, |app, cx| app.drain_backend(cx)).is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();

        Self {
            tx,
            queued_writes: WriteQueue::default(),
            manage_join: None,
            governance: crate::views::governance_view::GovernanceUi::new(window, cx),
            events,
            snapshots,
            state,
            observed_network_generation,
            observed_network_scope,
            route: Route::Chat,
            chat_target: None,
            dark,
            notice: None,
            notice_is_error: false,
            notifications: Rc::new(RefCell::new(host::platform::Notifications::default())),
            composer,
            _composer_events: composer_events,
            drafts: DraftStore::default(),
            sync_composer_from_draft: false,
            bot_editor_mode: BotEditorMode::Closed,
            bot_name_input,
            bot_project_input,
            bot_instructions_input,
            bot_memory_input,
            bot_agent_choice: DEFAULT_AGENT.into(),
            bot_model_input,
            bot_cwd_input,
            bot_target_node_input,
            bot_last_target_node: None,
            _bot_form_events: bot_form_events,
            bot_form_error: None,
            automate_authorized: None,
            local_config_open: false,
            local_config_bot_id: None,
            local_base_url_input,
            local_model_input,
            local_api_key_input,
            local_fallback_mode: DirectFallbackMode::WhenDisconnected,
            local_config_error: None,
            pending_local_key_clear: false,
            proposal_inputs: BTreeMap::new(),
            proposal_errors: BTreeMap::new(),
            ticket_create_open: false,
            ticket_title_input,
            ticket_agent_choice: DEFAULT_AGENT.into(),
            ticket_model_input,
            ticket_target_node_input,
            ticket_last_target_node: None,
            _ticket_target_events: ticket_target_events,
            ticket_cwd_input,
            ticket_prompt_input,
            ticket_form_error: None,
            pending_ticket_form_clear: false,
            retry_confirmation: None,
            pending_retry_fetch_ticket_id: None,
            retry_title_input,
            retry_model_input,
            retry_target_node_input,
            retry_last_target_node: None,
            _retry_target_events: retry_target_events,
            retry_cwd_input,
            retry_prompt_input,
            retry_form_error: None,
            pending_retry_seed: None,
            node_roots_input,
            node_roots_target: None,
            markdown_cache: HashMap::new(),
        }
    }

    pub(crate) fn palette(&self) -> Palette {
        if self.dark {
            Palette::dark()
        } else {
            Palette::light()
        }
    }

    pub(crate) fn effective_chat_target(&self) -> Option<ChatTarget> {
        if let Some(target) = &self.chat_target {
            return Some(target.clone());
        }
        self.state
            .selected_bot_id
            .clone()
            .or_else(|| self.state.bots.first().map(|b| b.bot_id.clone()))
            .map(ChatTarget::Bot)
    }

    fn drain_backend(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        let mut snapshot_changed = false;

        if self.snapshots.has_changed().unwrap_or(false) {
            self.state = self.snapshots.borrow_and_update().clone();
            changed = true;
            snapshot_changed = true;
        }

        if self.state.network_generation != self.observed_network_generation {
            self.manage_join = None;
            self.governance.reset();
            self.drafts.clear_network(&self.observed_network_scope);
            self.observed_network_generation = self.state.network_generation;
            self.observed_network_scope = self.state.network_scope_key();
            self.proposal_inputs.clear();
            self.proposal_errors.clear();
            self.bot_editor_mode = BotEditorMode::Closed;
            self.bot_last_target_node = None;
            self.bot_form_error = None;
            self.automate_authorized = None;
            self.local_config_open = false;
            self.local_config_bot_id = None;
            self.local_config_error = None;
            self.pending_local_key_clear = true;
            self.ticket_last_target_node = None;
            self.ticket_form_error = None;
            self.retry_confirmation = None;
            self.retry_last_target_node = None;
            self.retry_form_error = None;
            self.pending_retry_fetch_ticket_id = None;
            self.pending_retry_seed = None;
            self.node_roots_target = None;
            self.markdown_cache.clear();
            if matches!(self.chat_target, Some(ChatTarget::Bot(_))) {
                self.chat_target = None;
                self.sync_composer_from_draft = true;
            }
            changed = true;
        }

        if !self.state.connected
            || !self
                .state
                .pending_joins
                .iter()
                .any(|join| join.management_selected(self.manage_join.as_ref()))
        {
            self.manage_join = None;
        }
        while let Ok(ev) = self.events.try_recv() {
            changed = true;
            match ev {
                Event::Notice { text, error } => {
                    self.notice = Some(text);
                    self.notice_is_error = error;
                }
                Event::StateUpdated => {}
                Event::GovernanceDone {
                    generation,
                    text,
                    error,
                } => {
                    if self.snapshots.has_changed().unwrap_or(false) {
                        self.state = self.snapshots.borrow_and_update().clone();
                        snapshot_changed = true;
                    }
                    if generation == self.observed_network_generation {
                        self.governance.done(text.clone(), error);
                        if text.is_some() {
                            self.notice = text;
                            self.notice_is_error = error;
                        }
                    }
                }
                Event::WriteProcessed(generation, key) => {
                    // A completion can arrive between the snapshot check and this event.
                    if self.snapshots.has_changed().unwrap_or(false) {
                        self.state = self.snapshots.borrow_and_update().clone();
                        snapshot_changed = true;
                    }
                    self.queued_writes.processed(generation, key);
                }
                Event::BotCreated { bot_id, .. } => {
                    self.bot_editor_mode = BotEditorMode::Closed;
                    self.bot_form_error = None;
                    self.chat_target = Some(ChatTarget::Bot(bot_id));
                    self.sync_composer_from_draft = true;
                }
                Event::BotUpdated { bot_id, .. } => {
                    if matches!(&self.bot_editor_mode, BotEditorMode::Edit { bot_id: editing, .. } if editing == &bot_id)
                    {
                        self.bot_editor_mode = BotEditorMode::Closed;
                        self.bot_form_error = None;
                    }
                }
                Event::BotMessageAccepted { bot_id, call_ref } => {
                    let scope = self.state.network_scope_key();
                    let target = ChatTarget::Bot(bot_id);
                    let cleared = self
                        .drafts
                        .confirm_accepted(&scope, &target, Some(&call_ref));
                    if cleared && self.effective_chat_target().as_ref() == Some(&target) {
                        self.sync_composer_from_draft = true;
                    }
                }
                Event::BotSendFailed {
                    bot_id,
                    call_ref,
                    refused,
                    ..
                } => {
                    let scope = self.state.network_scope_key();
                    let target = ChatTarget::Bot(bot_id);
                    if refused {
                        self.drafts.mark_refused(&scope, &target);
                    } else {
                        self.drafts.mark_uncertain(&scope, &target, call_ref);
                    }
                }
                Event::BotProposalDecided { proposal_id, .. } => {
                    self.proposal_inputs.remove(&proposal_id);
                    self.proposal_errors.remove(&proposal_id);
                }
                Event::TicketDetailLoaded { ticket_id } => {
                    if self.pending_retry_fetch_ticket_id.as_deref() == Some(ticket_id.as_str()) {
                        self.pending_retry_fetch_ticket_id = None;
                        if let Some(detail) = self.state.ticket_details.get(&ticket_id).cloned()
                            && can_retry_ticket(detail.state)
                        {
                            self.pending_retry_seed = Some(detail);
                        }
                    }
                }
                Event::TicketCreated { .. } => {
                    self.ticket_create_open = false;
                    self.ticket_form_error = None;
                    self.pending_ticket_form_clear = true;
                }
                Event::TicketRetried { new_ticket_id, .. } => {
                    self.retry_confirmation = None;
                    self.retry_form_error = None;
                    self.pending_retry_seed = None;
                    self.route = Route::TicketDetail(new_ticket_id);
                }
                Event::BotDirectTurnCompleted { bot_id } => {
                    let scope = self.state.network_scope_key();
                    let target = ChatTarget::Bot(bot_id);
                    let cleared = self.drafts.confirm_accepted(&scope, &target, None);
                    if cleared && self.effective_chat_target().as_ref() == Some(&target) {
                        self.sync_composer_from_draft = true;
                    }
                }
                Event::WriteDiscarded(key) => {
                    if let WriteKey::BotSend(bot_id) = key {
                        let scope = self.state.network_scope_key();
                        self.drafts.mark_refused(&scope, &ChatTarget::Bot(bot_id));
                    }
                }
            }
        }

        // Default to first shared Bot if user has not explicitly picked one.
        if self.chat_target.is_none()
            && let Some(first) = self
                .state
                .selected_bot_id
                .clone()
                .or_else(|| self.state.bots.first().map(|b| b.bot_id.clone()))
        {
            self.chat_target = Some(ChatTarget::Bot(first));
            self.sync_composer_from_draft = true;
        }

        if snapshot_changed {
            if let Some((auth_bot_id, auth_rev)) = &self.automate_authorized
                && latest_bot_profile(&self.state, auth_bot_id).map(|b| b.revision.as_str())
                    != Some(auth_rev.as_str())
            {
                self.automate_authorized = None;
            }
            self.sync_markdown_cache(cx);
        }

        if changed {
            cx.notify();
        }
    }

    fn sync_markdown_cache(&mut self, cx: &mut Context<Self>) {
        let mut wanted: Vec<(String, String)> = Vec::new();
        for (bot_id, thread) in &self.state.bot_threads {
            for msg in &thread.messages {
                if msg.role == vibeface_client::BotRole::Assistant {
                    wanted.push((
                        format!("bot:{bot_id}:{}", msg.message_id),
                        msg.content.clone(),
                    ));
                }
            }
        }
        for (bot_id, direct) in &self.state.bot_direct {
            for turn in &direct.pending_turns {
                wanted.push((
                    format!("direct:{bot_id}:{}", turn.call_ref),
                    turn.reply.clone(),
                ));
            }
        }
        let keys: HashSet<String> = wanted.iter().map(|(k, _)| k.clone()).collect();
        self.markdown_cache.retain(|k, _| keys.contains(k));
        for (key, text) in wanted {
            if let Some((old, md)) = self.markdown_cache.get_mut(&key) {
                if old != &text {
                    md.replace(&text, cx);
                    *old = text;
                }
            } else {
                let md = Markdown::new(&text, cx);
                self.markdown_cache.insert(key, (text, md));
            }
        }
    }

    pub(crate) fn render_markdown_or_text(&self, key: &str, text: &str) -> AnyElement {
        if let Some((_, md)) = self.markdown_cache.get(key) {
            md.render().into_any_element()
        } else {
            div().child(text.to_owned()).into_any_element()
        }
    }

    fn flush_pending_input_syncs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.governance.flush(window, cx);
        if self.pending_local_key_clear {
            self.local_api_key_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.pending_local_key_clear = false;
        }

        if self.sync_composer_from_draft {
            let next_text = self
                .effective_chat_target()
                .map(|target| {
                    let scope = self.state.network_scope_key();
                    self.drafts.text(&scope, &target).to_owned()
                })
                .unwrap_or_default();
            self.composer
                .update(cx, |s, cx| s.set_value(next_text, window, cx));
            self.sync_composer_from_draft = false;
        }

        if self.pending_ticket_form_clear {
            self.ticket_title_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.ticket_prompt_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.pending_ticket_form_clear = false;
        }

        if let Some(detail) = self.pending_retry_seed.take() {
            self.seed_retry_confirmation(&detail, window, cx);
        }

        self.sync_pending_proposal_inputs(window, cx);
        self.sync_stale_fields_on_target_node_edit(window, cx);
    }

    fn sync_stale_fields_on_target_node_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.bot_editor_mode, BotEditorMode::Closed) {
            let current_target = self.bot_target_node_input.read(cx).value().to_string();
            if normalize_optional(&current_target) != self.bot_last_target_node {
                let current_cwd = self.bot_cwd_input.read(cx).value().to_string();
                let current_model = self.bot_model_input.read(cx).value().to_string();
                let transition = apply_node_change(
                    self.bot_last_target_node.as_deref(),
                    Some(&current_target),
                    &self.bot_agent_choice,
                    &current_cwd,
                    &current_model,
                    &self.state.nodes,
                );
                self.bot_last_target_node = normalize_optional(&current_target);
                if transition.changed {
                    self.bot_agent_choice = transition.agent;
                    self.bot_cwd_input
                        .update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
                    self.bot_model_input
                        .update(cx, |s, cx| s.set_value(transition.model, window, cx));
                }
            }
        }

        if self.ticket_create_open {
            let current_target = self.ticket_target_node_input.read(cx).value().to_string();
            if normalize_optional(&current_target) != self.ticket_last_target_node {
                let current_cwd = self.ticket_cwd_input.read(cx).value().to_string();
                let current_model = self.ticket_model_input.read(cx).value().to_string();
                let transition = apply_node_change(
                    self.ticket_last_target_node.as_deref(),
                    Some(&current_target),
                    &self.ticket_agent_choice,
                    &current_cwd,
                    &current_model,
                    &self.state.nodes,
                );
                self.ticket_last_target_node = normalize_optional(&current_target);
                if transition.changed {
                    self.ticket_agent_choice = transition.agent;
                    self.ticket_cwd_input
                        .update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
                    self.ticket_model_input
                        .update(cx, |s, cx| s.set_value(transition.model, window, cx));
                }
            }
        }

        if self.retry_confirmation.is_some() {
            let current_target = self.retry_target_node_input.read(cx).value().to_string();
            if normalize_optional(&current_target) != self.retry_last_target_node {
                let current_agent = self
                    .retry_confirmation
                    .as_ref()
                    .map(|c| c.agent.clone())
                    .unwrap_or_else(|| DEFAULT_AGENT.to_owned());
                let current_cwd = self.retry_cwd_input.read(cx).value().to_string();
                let current_model = self.retry_model_input.read(cx).value().to_string();
                let transition = apply_node_change(
                    self.retry_last_target_node.as_deref(),
                    Some(&current_target),
                    &current_agent,
                    &current_cwd,
                    &current_model,
                    &self.state.nodes,
                );
                self.retry_last_target_node = normalize_optional(&current_target);
                if transition.changed {
                    if let Some(c) = self.retry_confirmation.as_mut() {
                        c.agent = transition.agent;
                    }
                    self.retry_cwd_input
                        .update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
                    self.retry_model_input
                        .update(cx, |s, cx| s.set_value(transition.model, window, cx));
                }
            }
        }

        let proposal_ids: Vec<String> = self.proposal_inputs.keys().cloned().collect();
        for pid in proposal_ids {
            let Some(inputs) = self.proposal_inputs.get(&pid) else {
                continue;
            };
            let current_target = inputs.target_node.read(cx).value().to_string();
            if normalize_optional(&current_target) == inputs.last_target_node {
                continue;
            }
            let prev_target = inputs.last_target_node.clone();
            let current_agent = inputs.agent.clone();
            let current_cwd = inputs.cwd.read(cx).value().to_string();
            let current_model = inputs.model.read(cx).value().to_string();
            let transition = apply_node_change(
                prev_target.as_deref(),
                Some(&current_target),
                &current_agent,
                &current_cwd,
                &current_model,
                &self.state.nodes,
            );
            let entities = self.proposal_inputs.get_mut(&pid).and_then(|inputs| {
                inputs.last_target_node = normalize_optional(&current_target);
                transition.changed.then(|| {
                    inputs.agent = transition.agent;
                    (inputs.cwd.clone(), inputs.model.clone())
                })
            });
            if let Some((cwd_entity, model_entity)) = entities {
                cwd_entity.update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
                model_entity.update(cx, |s, cx| s.set_value(transition.model, window, cx));
            }
        }
    }

    fn sync_pending_proposal_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ChatTarget::Bot(bot_id)) = self.effective_chat_target() else {
            return;
        };
        let Some(thread) = self.state.bot_threads.get(&bot_id).cloned() else {
            return;
        };
        let mut active_pending_ids = HashSet::new();
        for msg in &thread.messages {
            for proposal in &msg.proposals {
                if proposal.state == ProposalState::Pending {
                    active_pending_ids.insert(proposal.proposal_id.clone());
                    // Seed the editor from the live draft only.
                    if !self.proposal_inputs.contains_key(&proposal.proposal_id)
                        && !self.state.cached_bot_threads.contains(&bot_id)
                    {
                        let draft = &proposal.draft;
                        let title = cx
                            .new(|cx| InputState::new(window, cx).placeholder("工单标题（必填）"));
                        title.update(cx, |s, cx| s.set_value(draft.title.clone(), window, cx));

                        let model =
                            cx.new(|cx| InputState::new(window, cx).placeholder("模型（可选）"));
                        model.update(cx, |s, cx| {
                            s.set_value(draft.model.clone().unwrap_or_default(), window, cx)
                        });

                        let target_node = cx.new(|cx| {
                            InputState::new(window, cx)
                                .placeholder("目标节点 ID（留空使用当前连接节点）")
                        });
                        target_node.update(cx, |s, cx| {
                            s.set_value(draft.target_node.clone().unwrap_or_default(), window, cx)
                        });

                        let cwd = cx.new(|cx| {
                            InputState::new(window, cx).placeholder("工作目录绝对路径（必填）")
                        });
                        cwd.update(cx, |s, cx| s.set_value(draft.cwd.clone(), window, cx));

                        let prompt = cx.new(|cx| {
                            TextareaState::new(window, cx).placeholder("任务提示词（必填）")
                        });
                        prompt.update(cx, |s, cx| s.set_value(draft.prompt.clone(), window, cx));

                        let subscriptions = vec![
                            cx.subscribe(&title, |_, _, event, cx| {
                                if matches!(event, InputEvent::Change) {
                                    cx.notify();
                                }
                            }),
                            cx.subscribe(&model, |_, _, event, cx| {
                                if matches!(event, InputEvent::Change) {
                                    cx.notify();
                                }
                            }),
                            cx.subscribe(&target_node, |_, _, event, cx| {
                                if matches!(event, InputEvent::Change) {
                                    cx.notify();
                                }
                            }),
                            cx.subscribe(&cwd, |_, _, event, cx| {
                                if matches!(event, InputEvent::Change) {
                                    cx.notify();
                                }
                            }),
                            cx.subscribe(&prompt, |_, _, event, cx| {
                                if matches!(event, InputEvent::Change) {
                                    cx.notify();
                                }
                            }),
                        ];

                        let agent = if draft.agent.trim().is_empty() {
                            DEFAULT_AGENT.to_owned()
                        } else {
                            draft.agent.clone()
                        };
                        self.proposal_inputs.insert(
                            proposal.proposal_id.clone(),
                            ProposalInputs {
                                title,
                                agent,
                                model,
                                target_node,
                                last_target_node: draft
                                    .target_node
                                    .as_deref()
                                    .and_then(normalize_optional),
                                cwd,
                                prompt,
                                depends_on: draft.depends_on.clone(),
                                _subscriptions: subscriptions,
                            },
                        );
                    }
                }
            }
        }
        self.proposal_inputs
            .retain(|id, _| active_pending_ids.contains(id));
        self.proposal_errors
            .retain(|id, _| active_pending_ids.contains(id));
    }

    pub(crate) fn switch_chat_target(
        &mut self,
        next: ChatTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.state.network_scope_key();
        if let Some(current) = self.effective_chat_target() {
            let current_text = self.composer.read(cx).value().to_string();
            self.drafts.set_text(&scope, &current, current_text);
        }
        self.bot_editor_mode = BotEditorMode::Closed;
        self.bot_form_error = None;
        self.automate_authorized = None;
        self.local_config_open = false;
        self.local_config_bot_id = None;
        self.local_config_error = None;
        self.local_api_key_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.chat_target = Some(next.clone());
        let restored = self.drafts.text(&scope, &next).to_owned();
        self.composer
            .update(cx, |s, cx| s.set_value(restored, window, cx));
        let ChatTarget::Bot(bot_id) = next;
        let _ = self.tx.send(Command::SelectBot(bot_id));
        cx.notify();
    }

    pub(crate) fn toggle_bot_direct_panel(
        &mut self,
        bot_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local_config_open && self.local_config_bot_id.as_deref() == Some(bot_id) {
            self.local_config_open = false;
            self.local_config_error = None;
            cx.notify();
            return;
        }
        let endpoint = self
            .state
            .bot_direct
            .get(bot_id)
            .and_then(|d| d.endpoint.as_ref())
            .unwrap_or(&self.state.direct_defaults)
            .clone();
        self.local_fallback_mode = self
            .state
            .bot_direct
            .get(bot_id)
            .map(|d| d.mode)
            .unwrap_or_default();
        self.local_base_url_input
            .update(cx, |s, cx| s.set_value(endpoint.api_base_url, window, cx));
        self.local_model_input
            .update(cx, |s, cx| s.set_value(endpoint.api_model, window, cx));
        self.local_api_key_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.local_config_bot_id = Some(bot_id.to_owned());
        self.local_config_error = None;
        self.local_config_open = true;
        cx.notify();
    }

    pub(crate) fn open_create_bot_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bot_editor_mode = BotEditorMode::Create;
        self.bot_form_error = None;
        if !self
            .state
            .writes
            .get(&WriteKey::BotCreate)
            .is_some_and(|w| w.is_locked())
        {
            self.bot_agent_choice = DEFAULT_AGENT.into();
            self.bot_name_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.bot_project_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.bot_instructions_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.bot_memory_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.bot_model_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.bot_cwd_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.bot_last_target_node = None;
            self.bot_target_node_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.route = Route::Chat;
        cx.notify();
    }

    pub(crate) fn open_edit_bot_form(
        &mut self,
        bot: &BotProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bot_editor_mode = BotEditorMode::Edit {
            bot_id: bot.bot_id.clone(),
            base_revision: bot.revision.clone(),
        };
        self.bot_form_error = None;
        if !self
            .state
            .writes
            .get(&WriteKey::BotUpdate(bot.bot_id.clone()))
            .is_some_and(|w| w.is_locked())
        {
            self.bot_agent_choice = if bot.agent.trim().is_empty() {
                DEFAULT_AGENT.into()
            } else {
                bot.agent.clone()
            };
            self.bot_name_input
                .update(cx, |s, cx| s.set_value(bot.name.clone(), window, cx));
            self.bot_project_input
                .update(cx, |s, cx| s.set_value(bot.project.clone(), window, cx));
            self.bot_instructions_input.update(cx, |s, cx| {
                s.set_value(bot.instructions.clone(), window, cx)
            });
            self.bot_memory_input
                .update(cx, |s, cx| s.set_value(bot.memory.clone(), window, cx));
            self.bot_model_input.update(cx, |s, cx| {
                s.set_value(bot.model.clone().unwrap_or_default(), window, cx)
            });
            self.bot_cwd_input
                .update(cx, |s, cx| s.set_value(bot.cwd.clone(), window, cx));
            self.bot_last_target_node = bot.target_node.as_deref().and_then(normalize_optional);
            self.bot_target_node_input.update(cx, |s, cx| {
                s.set_value(bot.target_node.clone().unwrap_or_default(), window, cx)
            });
        }
        cx.notify();
    }

    fn queue_write(&mut self, payload: FrozenWritePayload) {
        if let Err(message) =
            self.queued_writes
                .submit(&self.tx, self.state.network_generation, payload)
        {
            self.notice = Some(message);
            self.notice_is_error = true;
        }
    }

    pub(crate) fn submit_bot_form(&mut self, cx: &mut Context<Self>) {
        if !self.state.connected {
            self.bot_form_error = Some("当前未连接到个人网络，无法保存 Bot 设置。".into());
            cx.notify();
            return;
        }
        let name = self.bot_name_input.read(cx).value().to_string();
        let instructions = self.bot_instructions_input.read(cx).value().to_string();
        let memory = self.bot_memory_input.read(cx).value().to_string();
        let project = self.bot_project_input.read(cx).value().to_string();
        let agent = self.bot_agent_choice.clone();
        let model = self.bot_model_input.read(cx).value().to_string();
        let target_node = self.bot_target_node_input.read(cx).value().to_string();
        let cwd = self.bot_cwd_input.read(cx).value().to_string();

        match &self.bot_editor_mode {
            BotEditorMode::Closed => {}
            BotEditorMode::Create => {
                if self
                    .state
                    .writes
                    .get(&WriteKey::BotCreate)
                    .is_some_and(|w| w.is_locked())
                {
                    self.bot_form_error =
                        Some("上次创建结果未确认，请先刷新对账后再决定重试或放弃。".into());
                    cx.notify();
                    return;
                }
                let call_ref = uuid::Uuid::new_v4().to_string();
                match build_bot_create_request(
                    call_ref,
                    &name,
                    &instructions,
                    &memory,
                    &project,
                    &agent,
                    &model,
                    &target_node,
                    &cwd,
                ) {
                    Ok(req) => {
                        self.bot_form_error = None;
                        self.queue_write(FrozenWritePayload::BotCreate(req));
                    }
                    Err(err) => {
                        self.bot_form_error = Some(err);
                    }
                }
            }
            BotEditorMode::Edit {
                bot_id,
                base_revision,
            } => {
                if self
                    .state
                    .writes
                    .get(&WriteKey::BotUpdate(bot_id.clone()))
                    .is_some_and(|w| w.is_locked())
                {
                    self.bot_form_error =
                        Some("上次保存结果未确认，请先刷新对账后再决定重试或放弃。".into());
                    cx.notify();
                    return;
                }
                let call_ref = uuid::Uuid::new_v4().to_string();
                match build_bot_update_request(
                    bot_id.clone(),
                    base_revision.clone(),
                    call_ref,
                    &name,
                    &instructions,
                    &memory,
                    &project,
                    &agent,
                    &model,
                    &target_node,
                    &cwd,
                ) {
                    Ok(req) => {
                        self.bot_form_error = None;
                        self.queue_write(FrozenWritePayload::BotUpdate(req));
                    }
                    Err(err) => {
                        self.bot_form_error = Some(err);
                    }
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn select_bot_target_node(
        &mut self,
        next: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_cwd = self.bot_cwd_input.read(cx).value().to_string();
        let current_model = self.bot_model_input.read(cx).value().to_string();
        let transition = apply_node_change(
            self.bot_last_target_node.as_deref(),
            next.as_deref(),
            &self.bot_agent_choice,
            &current_cwd,
            &current_model,
            &self.state.nodes,
        );
        self.bot_last_target_node = next.as_deref().and_then(normalize_optional);
        self.bot_target_node_input.update(cx, |s, cx| {
            s.set_value(transition.target_node.clone(), window, cx)
        });
        if transition.changed {
            self.bot_agent_choice = transition.agent;
            self.bot_cwd_input
                .update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
            self.bot_model_input
                .update(cx, |s, cx| s.set_value(transition.model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn select_bot_agent(
        &mut self,
        next: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_model = self.bot_model_input.read(cx).value().to_string();
        let (changed, agent, model) =
            apply_agent_change(&self.bot_agent_choice, &next, &current_model);
        self.bot_agent_choice = agent;
        if changed {
            self.bot_model_input
                .update(cx, |s, cx| s.set_value(model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn select_proposal_target_node(
        &mut self,
        proposal_id: &str,
        next: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.proposal_inputs.get(proposal_id) else {
            return;
        };
        let prev_target = entry.last_target_node.clone();
        let current_agent = entry.agent.clone();
        let current_cwd = entry.cwd.read(cx).value().to_string();
        let current_model = entry.model.read(cx).value().to_string();
        let target_entity = entry.target_node.clone();
        let cwd_entity = entry.cwd.clone();
        let model_entity = entry.model.clone();
        let transition = apply_node_change(
            prev_target.as_deref(),
            next.as_deref(),
            &current_agent,
            &current_cwd,
            &current_model,
            &self.state.nodes,
        );
        if let Some(entry) = self.proposal_inputs.get_mut(proposal_id) {
            entry.last_target_node = next.as_deref().and_then(normalize_optional);
            if transition.changed {
                entry.agent = transition.agent;
            }
        }
        target_entity.update(cx, |s, cx| {
            s.set_value(transition.target_node.clone(), window, cx)
        });
        if transition.changed {
            cwd_entity.update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
            model_entity.update(cx, |s, cx| s.set_value(transition.model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn select_proposal_agent(
        &mut self,
        proposal_id: &str,
        next: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.proposal_inputs.get(proposal_id) else {
            return;
        };
        let current_agent = entry.agent.clone();
        let current_model = entry.model.read(cx).value().to_string();
        let model_entity = entry.model.clone();
        let (changed, agent, model) = apply_agent_change(&current_agent, &next, &current_model);
        if let Some(entry) = self.proposal_inputs.get_mut(proposal_id) {
            entry.agent = agent;
        }
        if changed {
            model_entity.update(cx, |s, cx| s.set_value(model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn revert_proposal_edits(
        &mut self,
        proposal_id: &str,
        draft: &TicketDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entities = self.proposal_inputs.get_mut(proposal_id).map(|entry| {
            entry.agent = if draft.agent.trim().is_empty() {
                DEFAULT_AGENT.to_owned()
            } else {
                draft.agent.clone()
            };
            entry.last_target_node = draft.target_node.as_deref().and_then(normalize_optional);
            entry.depends_on = draft.depends_on.clone();
            (
                entry.title.clone(),
                entry.model.clone(),
                entry.target_node.clone(),
                entry.cwd.clone(),
                entry.prompt.clone(),
            )
        });
        if let Some((title, model, target_node, cwd, prompt)) = entities {
            title.update(cx, |s, cx| s.set_value(draft.title.clone(), window, cx));
            model.update(cx, |s, cx| {
                s.set_value(draft.model.clone().unwrap_or_default(), window, cx)
            });
            target_node.update(cx, |s, cx| {
                s.set_value(draft.target_node.clone().unwrap_or_default(), window, cx)
            });
            cwd.update(cx, |s, cx| s.set_value(draft.cwd.clone(), window, cx));
            prompt.update(cx, |s, cx| s.set_value(draft.prompt.clone(), window, cx));
        }
        self.proposal_errors.remove(proposal_id);
        cx.notify();
    }

    pub(crate) fn select_ticket_target_node(
        &mut self,
        next: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_cwd = self.ticket_cwd_input.read(cx).value().to_string();
        let current_model = self.ticket_model_input.read(cx).value().to_string();
        let transition = apply_node_change(
            self.ticket_last_target_node.as_deref(),
            next.as_deref(),
            &self.ticket_agent_choice,
            &current_cwd,
            &current_model,
            &self.state.nodes,
        );
        self.ticket_last_target_node = next.as_deref().and_then(normalize_optional);
        self.ticket_target_node_input.update(cx, |s, cx| {
            s.set_value(transition.target_node.clone(), window, cx)
        });
        if transition.changed {
            self.ticket_agent_choice = transition.agent;
            self.ticket_cwd_input
                .update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
            self.ticket_model_input
                .update(cx, |s, cx| s.set_value(transition.model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn select_ticket_agent(
        &mut self,
        next: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_model = self.ticket_model_input.read(cx).value().to_string();
        let (changed, agent, model) =
            apply_agent_change(&self.ticket_agent_choice, &next, &current_model);
        self.ticket_agent_choice = agent;
        if changed {
            self.ticket_model_input
                .update(cx, |s, cx| s.set_value(model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn select_retry_target_node(
        &mut self,
        next: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_agent = self
            .retry_confirmation
            .as_ref()
            .map(|c| c.agent.clone())
            .unwrap_or_else(|| DEFAULT_AGENT.to_owned());
        let current_cwd = self.retry_cwd_input.read(cx).value().to_string();
        let current_model = self.retry_model_input.read(cx).value().to_string();
        let transition = apply_node_change(
            self.retry_last_target_node.as_deref(),
            next.as_deref(),
            &current_agent,
            &current_cwd,
            &current_model,
            &self.state.nodes,
        );
        self.retry_last_target_node = next.as_deref().and_then(normalize_optional);
        self.retry_target_node_input.update(cx, |s, cx| {
            s.set_value(transition.target_node.clone(), window, cx)
        });
        if transition.changed {
            if let Some(c) = self.retry_confirmation.as_mut() {
                c.agent = transition.agent;
            }
            self.retry_cwd_input
                .update(cx, |s, cx| s.set_value(transition.cwd, window, cx));
            self.retry_model_input
                .update(cx, |s, cx| s.set_value(transition.model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn select_retry_agent(
        &mut self,
        next: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_agent = self
            .retry_confirmation
            .as_ref()
            .map(|c| c.agent.clone())
            .unwrap_or_else(|| DEFAULT_AGENT.to_owned());
        let current_model = self.retry_model_input.read(cx).value().to_string();
        let (changed, agent, model) = apply_agent_change(&current_agent, &next, &current_model);
        if let Some(c) = self.retry_confirmation.as_mut() {
            c.agent = agent;
        }
        if changed {
            self.retry_model_input
                .update(cx, |s, cx| s.set_value(model, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn bot_editor_has_unsubmitted_edits(
        &self,
        bot_id: &str,
        cx: &Context<Self>,
    ) -> bool {
        let BotEditorMode::Edit {
            bot_id: editing_id, ..
        } = &self.bot_editor_mode
        else {
            return false;
        };
        if editing_id != bot_id {
            return false;
        }
        let Some(latest) = latest_bot_profile(&self.state, bot_id) else {
            return false;
        };
        let name = self.bot_name_input.read(cx).value().to_string();
        let instructions = self.bot_instructions_input.read(cx).value().to_string();
        let memory = self.bot_memory_input.read(cx).value().to_string();
        let project = self.bot_project_input.read(cx).value().to_string();
        let model = self.bot_model_input.read(cx).value().to_string();
        let target_node = self.bot_target_node_input.read(cx).value().to_string();
        let cwd = self.bot_cwd_input.read(cx).value().to_string();
        bot_profile_has_unsubmitted_edits(
            latest,
            &name,
            &instructions,
            &memory,
            &project,
            &self.bot_agent_choice,
            &model,
            &target_node,
            &cwd,
        )
    }

    pub(crate) fn edited_pending_proposal_ids(
        &self,
        bot_id: &str,
        cx: &Context<Self>,
    ) -> HashSet<String> {
        let mut edited = HashSet::new();
        let Some(thread) = self.state.bot_threads.get(bot_id) else {
            return edited;
        };
        for msg in &thread.messages {
            for proposal in &msg.proposals {
                if proposal.state != ProposalState::Pending {
                    continue;
                }
                let Some(inputs) = self.proposal_inputs.get(&proposal.proposal_id) else {
                    continue;
                };
                let title = inputs.title.read(cx).value().to_string();
                let prompt = inputs.prompt.read(cx).value().to_string();
                let cwd = inputs.cwd.read(cx).value().to_string();
                let target_node = inputs.target_node.read(cx).value().to_string();
                let model = inputs.model.read(cx).value().to_string();
                if proposal_has_unsubmitted_edits(
                    &proposal.draft,
                    &title,
                    &prompt,
                    &cwd,
                    &target_node,
                    &inputs.agent,
                    &model,
                ) {
                    edited.insert(proposal.proposal_id.clone());
                }
            }
        }
        edited
    }

    pub(crate) fn locked_proposal_ids(&self, bot_id: &str) -> HashSet<String> {
        self.state
            .writes
            .iter()
            .filter_map(|(key, status)| match key {
                WriteKey::BotDecide {
                    bot_id: owner,
                    proposal_id,
                } if owner == bot_id && status.is_locked() => Some(proposal_id.clone()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn locked_cancel_ticket_ids(&self) -> HashSet<String> {
        self.state
            .writes
            .iter()
            .filter_map(|(key, status)| match key {
                WriteKey::TicketCancel(ticket_id) if status.is_locked() => Some(ticket_id.clone()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn prefill_revise_composer(
        &mut self,
        bot_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.composer.read(cx).value().to_string();
        let trimmed = current.trim();
        let next = if trimmed.starts_with("修改工单：")
            || trimmed.starts_with("修改工单:")
            || trimmed.starts_with("修改草稿：")
            || trimmed.starts_with("修改草稿:")
        {
            current
        } else if trimmed.is_empty() {
            "修改工单：".to_owned()
        } else {
            format!("修改工单：{trimmed}")
        };
        let scope = self.state.network_scope_key();
        let target = ChatTarget::Bot(bot_id.to_owned());
        self.drafts.set_text(&scope, &target, next.clone());
        self.composer
            .update(cx, |s, cx| s.set_value(next, window, cx));
        cx.notify();
    }

    pub(crate) fn submit_visible_chat_action(
        &mut self,
        bot_id: String,
        content: &'static str,
        expected_work: BotWork,
        cx: &mut Context<Self>,
    ) {
        let direct_state = self.state.bot_direct.get(&bot_id);
        let destination = self.state.direct_destination(&bot_id);
        if destination.is_some() {
            self.notice = Some("本机 HTTPS 直连仅支持聊天，无法执行工单操作。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        if direct_state.is_some_and(|d| d.unsaved)
            || self.drafts.destination_changed(&self.state, &bot_id)
        {
            self.notice = Some("请先保存回复或确认新的发送目标。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        if !self.state.connected {
            self.notice = Some("当前未连接到个人网络，无法执行工单操作。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        let key = WriteKey::BotSend(bot_id.clone());
        if let Some(status) = self.state.writes.get(&key) {
            if status.is_in_flight() {
                return;
            }
            if status.is_uncertain() {
                self.notice = Some("上一条发送结果尚未确认，请先刷新对账后再决定是否重试。".into());
                self.notice_is_error = true;
                cx.notify();
                return;
            }
        }
        let (Some(thread), Some(latest_profile)) = (
            self.state.live_bot_thread(&bot_id),
            latest_bot_profile(&self.state, &bot_id),
        ) else {
            return;
        };
        let edited = self.edited_pending_proposal_ids(&bot_id, cx);
        let locked_props = self.locked_proposal_ids(&bot_id);
        let locked_cancels = self.locked_cancel_ticket_ids();
        let bot_dirty = self.bot_editor_has_unsubmitted_edits(&bot_id, cx);
        match resolve_chat_work_action(
            content,
            thread,
            latest_profile,
            &edited,
            &locked_props,
            &locked_cancels,
            bot_dirty,
        ) {
            ChatWorkResolution::Work(resolved_work) if resolved_work == expected_work => {
                let req = BotSendRequest {
                    bot_id,
                    content: content.to_owned(),
                    call_ref: uuid::Uuid::new_v4().to_string(),
                    intent: BotIntent::Chat,
                    work: Some(resolved_work),
                };
                if let Err(err) = req.validate() {
                    self.notice = Some(err);
                    self.notice_is_error = true;
                    cx.notify();
                    return;
                }
                self.queue_write(FrozenWritePayload::BotSend(req));
            }
            ChatWorkResolution::Blocked(reason) => {
                self.notice = Some(reason);
                self.notice_is_error = true;
            }
            _ => {
                self.notice = Some("当前待处理状态已变化，请刷新后再试。".into());
                self.notice_is_error = true;
            }
        }
        cx.notify();
    }

    pub(crate) fn toggle_automate_authorization(
        &mut self,
        bot_id: String,
        revision: String,
        cx: &mut Context<Self>,
    ) {
        let already = self
            .automate_authorized
            .as_ref()
            .is_some_and(|(id, rev)| id == &bot_id && rev == &revision);
        if already {
            self.automate_authorized = None;
        } else {
            self.automate_authorized = Some((bot_id, revision));
        }
        cx.notify();
    }

    pub(crate) fn submit_authorized_automate(&mut self, cx: &mut Context<Self>) {
        let content = self.composer.read(cx).value().to_string();
        if content.trim().is_empty() {
            return;
        }
        let Some(ChatTarget::Bot(bot_id)) = self.effective_chat_target() else {
            return;
        };
        let scope = self.state.network_scope_key();
        let direct_state = self.state.bot_direct.get(&bot_id);
        let destination = self.state.direct_destination(&bot_id);
        if destination.is_some() {
            self.automate_authorized = None;
            self.notice = Some("本机 HTTPS 直连仅支持聊天，不能自动派发工单。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        if direct_state.is_some_and(|d| d.unsaved)
            || self.drafts.destination_changed(&self.state, &bot_id)
        {
            self.notice = Some("请先保存回复或确认新的发送目标。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        if !self.state.connected {
            self.notice = Some("当前未连接到个人网络，无法自动派发工单。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        let key = WriteKey::BotSend(bot_id.clone());
        if let Some(status) = self.state.writes.get(&key) {
            if status.is_in_flight() {
                return;
            }
            if status.is_uncertain() {
                self.notice = Some("上一条发送结果尚未确认，请先刷新对账后再决定是否重试。".into());
                self.notice_is_error = true;
                cx.notify();
                return;
            }
        }
        let Some(bot) = latest_bot_profile(&self.state, &bot_id).cloned() else {
            self.automate_authorized = None;
            cx.notify();
            return;
        };
        let bot_dirty = self.bot_editor_has_unsubmitted_edits(&bot_id, cx);
        let auth_pair = self
            .automate_authorized
            .as_ref()
            .map(|(b, r)| (b.as_str(), r.as_str()));
        let call_ref = self.drafts.begin_submit(
            &scope,
            &ChatTarget::Bot(bot_id.clone()),
            content.clone(),
            || uuid::Uuid::new_v4().to_string(),
        );
        match build_authorized_automate_send(
            &bot,
            &self.state.nodes,
            bot_dirty,
            auth_pair,
            content,
            call_ref,
        ) {
            Ok(req) => {
                self.automate_authorized = None;
                self.queue_write(FrozenWritePayload::BotSend(req));
            }
            Err(err) => {
                self.drafts.mark_refused(&scope, &ChatTarget::Bot(bot_id));
                self.automate_authorized = None;
                self.notice = Some(err);
                self.notice_is_error = true;
            }
        }
        cx.notify();
    }

    pub(crate) fn submit_composer(&mut self, intent: BotIntent, cx: &mut Context<Self>) {
        let content = self.composer.read(cx).value().to_string();
        if content.trim().is_empty() {
            return;
        }
        let Some(ChatTarget::Bot(bot_id)) = self.effective_chat_target() else {
            return;
        };
        let scope = self.state.network_scope_key();
        let direct_state = self.state.bot_direct.get(&bot_id);
        let destination = self.state.direct_destination(&bot_id).cloned();

        if direct_state.is_some_and(|d| d.unsaved)
            || self.drafts.destination_changed(&self.state, &bot_id)
        {
            self.notice = Some("请先保存回复或确认新的发送目标。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        if let Some(endpoint) = destination {
            if self
                .state
                .writes
                .get(&WriteKey::BotSend(bot_id.clone()))
                .is_some_and(|status| status.is_locked())
            {
                self.notice = Some("请先确认上一条消息的发送状态。".into());
                self.notice_is_error = true;
                cx.notify();
                return;
            }
            if intent == BotIntent::Ticket {
                self.notice = Some(
                    "本机 HTTPS 直连仅支持聊天，不能生成工单草稿或调用工具；请连接节点后使用。"
                        .into(),
                );
                self.notice_is_error = true;
                cx.notify();
                return;
            }
            if direct_state.is_some_and(|d| d.busy)
                || !self
                    .queued_writes
                    .reserve_direct(self.state.network_generation, &bot_id)
            {
                return;
            }
            self.drafts.begin_submit(
                &scope,
                &ChatTarget::Bot(bot_id.clone()),
                content.clone(),
                || uuid::Uuid::new_v4().to_string(),
            );
            let network_generation = self.state.network_generation;
            if self
                .tx
                .send(Command::SendBotDirectChat {
                    network_generation,
                    endpoint,
                    bot_id: bot_id.clone(),
                    content,
                })
                .is_err()
            {
                self.queued_writes
                    .processed(network_generation, WriteKey::BotSend(bot_id));
                self.notice = Some("消息发送失败。".into());
                self.notice_is_error = true;
            }
            cx.notify();
            return;
        }

        if !self.state.connected {
            self.notice = Some("节点离线，草稿已保留。可在上方配置本机 API 继续聊。".into());
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        let key = WriteKey::BotSend(bot_id.clone());
        if let Some(status) = self.state.writes.get(&key) {
            if status.is_in_flight() {
                return;
            }
            if status.is_uncertain() {
                self.notice = Some("上一条发送结果尚未确认，请先刷新对账后再决定是否重试。".into());
                self.notice_is_error = true;
                cx.notify();
                return;
            }
        }
        let work = if intent == BotIntent::Chat {
            if let (Some(thread), Some(latest_profile)) = (
                self.state.live_bot_thread(&bot_id),
                latest_bot_profile(&self.state, &bot_id),
            ) {
                let edited = self.edited_pending_proposal_ids(&bot_id, cx);
                let locked_props = self.locked_proposal_ids(&bot_id);
                let locked_cancels = self.locked_cancel_ticket_ids();
                let bot_dirty = self.bot_editor_has_unsubmitted_edits(&bot_id, cx);
                match resolve_chat_work_action(
                    &content,
                    thread,
                    latest_profile,
                    &edited,
                    &locked_props,
                    &locked_cancels,
                    bot_dirty,
                ) {
                    ChatWorkResolution::OrdinaryChat => None,
                    ChatWorkResolution::Work(action) => Some(action),
                    ChatWorkResolution::Blocked(reason) => {
                        self.notice = Some(reason);
                        self.notice_is_error = true;
                        cx.notify();
                        return;
                    }
                }
            } else if crate::views::bots_state::parse_exact_chat_work_command(&content).is_some() {
                self.notice = Some("请先刷新对话，核对工单状态后再操作。".into());
                self.notice_is_error = true;
                cx.notify();
                return;
            } else {
                None
            }
        } else {
            None
        };
        let call_ref = self.drafts.begin_submit(
            &scope,
            &ChatTarget::Bot(bot_id.clone()),
            content.clone(),
            || uuid::Uuid::new_v4().to_string(),
        );
        let req = BotSendRequest {
            work,
            bot_id,
            content,
            call_ref,
            intent,
        };
        if let Err(err) = req.validate() {
            self.drafts
                .mark_refused(&scope, &ChatTarget::Bot(req.bot_id));
            self.notice = Some(err);
            self.notice_is_error = true;
            cx.notify();
            return;
        }
        self.queue_write(FrozenWritePayload::BotSend(req));
        cx.notify();
    }

    pub(crate) fn authorize_bot_direct(&mut self, bot_id: String, cx: &mut Context<Self>) {
        let base_url = self.local_base_url_input.read(cx).value().trim().to_owned();
        let model = self.local_model_input.read(cx).value().trim().to_owned();
        let api_key = self.local_api_key_input.read(cx).value().to_string();
        if let Err(err) = validate_https_endpoint(&base_url, &model) {
            self.local_config_error = Some(err);
            cx.notify();
            return;
        }
        if api_key.trim().is_empty() {
            self.local_config_error = Some("请填写 API Key（仅存当前内存，不落盘）。".into());
            cx.notify();
            return;
        }
        self.local_config_error = None;
        self.local_config_open = false;
        self.pending_local_key_clear = true;
        let _ = self.tx.send(Command::AuthorizeBotDirect {
            network_generation: self.state.network_generation,
            bot_id,
            base_url,
            model,
            api_key: zeroize::Zeroizing::new(api_key),
            mode: self.local_fallback_mode,
        });
        cx.notify();
    }

    pub(crate) fn clear_bot_direct_key(&mut self, bot_id: String, cx: &mut Context<Self>) {
        self.local_config_error = None;
        self.local_fallback_mode = DirectFallbackMode::WhenDisconnected;
        self.pending_local_key_clear = true;
        let _ = self.tx.send(Command::ClearBotDirectKey { bot_id });
        cx.notify();
    }

    pub(crate) fn set_bot_direct_mode(
        &mut self,
        bot_id: String,
        mode: DirectFallbackMode,
        cx: &mut Context<Self>,
    ) {
        self.local_fallback_mode = mode;
        if self
            .state
            .bot_direct
            .get(&bot_id)
            .is_some_and(|d| d.is_authorized())
        {
            let _ = self.tx.send(Command::SetBotDirectMode { bot_id, mode });
        }
        cx.notify();
    }

    pub(crate) fn decide_proposal(
        &mut self,
        bot_id: String,
        proposal_id: String,
        decision: BotDecision,
        cx: &mut Context<Self>,
    ) {
        if !self.state.connected {
            self.proposal_errors
                .insert(proposal_id, "当前未连接到个人网络，无法提交确认。".into());
            cx.notify();
            return;
        }
        let key = WriteKey::BotDecide {
            bot_id: bot_id.clone(),
            proposal_id: proposal_id.clone(),
        };
        if let Some(status) = self.state.writes.get(&key) {
            if status.is_in_flight() {
                return;
            }
            if status.is_uncertain() {
                self.proposal_errors.insert(
                    proposal_id,
                    "上次操作结果未确认，请先刷新对账，切勿盲目重复派发。".into(),
                );
                cx.notify();
                return;
            }
        }

        let call_ref = uuid::Uuid::new_v4().to_string();
        let req = match decision {
            BotDecision::Dispatch => {
                let Some(inputs) = self.proposal_inputs.get(&proposal_id) else {
                    return;
                };
                let title = inputs.title.read(cx).value().to_string();
                let prompt = inputs.prompt.read(cx).value().to_string();
                let cwd = inputs.cwd.read(cx).value().to_string();
                let target_node = inputs.target_node.read(cx).value().to_string();
                let agent = inputs.agent.clone();
                let model = inputs.model.read(cx).value().to_string();
                let depends_on = self
                    .state
                    .bot_threads
                    .get(&bot_id)
                    .and_then(|thread| {
                        thread
                            .messages
                            .iter()
                            .flat_map(|m| m.proposals.iter())
                            .find(|p| p.proposal_id == proposal_id)
                            .map(|p| p.draft.depends_on.clone())
                    })
                    .unwrap_or_else(|| inputs.depends_on.clone());

                let draft = match build_proposal_ticket_draft(
                    &title,
                    &prompt,
                    &cwd,
                    &target_node,
                    &agent,
                    &model,
                    depends_on,
                ) {
                    Ok(d) => d,
                    Err(err) => {
                        self.proposal_errors.insert(proposal_id, err);
                        cx.notify();
                        return;
                    }
                };
                let resolved = resolve_ticket_target(
                    draft.target_node.as_deref(),
                    &self.state.nodes,
                    self.state.connected_node_id.as_deref(),
                );
                match build_bot_decide_request(
                    bot_id,
                    proposal_id.clone(),
                    call_ref,
                    BotDecision::Dispatch,
                    Some(draft),
                    Some(&resolved),
                ) {
                    Ok(r) => r,
                    Err(err) => {
                        self.proposal_errors.insert(proposal_id, err);
                        cx.notify();
                        return;
                    }
                }
            }
            BotDecision::Dismiss => match build_bot_decide_request(
                bot_id,
                proposal_id.clone(),
                call_ref,
                BotDecision::Dismiss,
                None,
                None,
            ) {
                Ok(r) => r,
                Err(err) => {
                    self.proposal_errors.insert(proposal_id, err);
                    cx.notify();
                    return;
                }
            },
        };

        self.proposal_errors.remove(&proposal_id);
        self.queue_write(FrozenWritePayload::BotDecide(req));
        cx.notify();
    }

    pub(crate) fn resume_dispatching_proposal(
        &mut self,
        req: BotDecideRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.state.connected {
            return;
        }
        let key = WriteKey::BotDecide {
            bot_id: req.bot_id.clone(),
            proposal_id: req.proposal_id.clone(),
        };
        if self.state.writes.get(&key).is_some_and(|w| w.is_locked()) {
            return;
        }
        self.queue_write(FrozenWritePayload::BotDecide(req));
        cx.notify();
    }

    pub(crate) fn submit_direct_ticket(&mut self, cx: &mut Context<Self>) {
        if !self.state.connected {
            self.ticket_form_error = Some("当前未连接到个人网络，无法派发工单。".into());
            cx.notify();
            return;
        }
        if self
            .state
            .writes
            .get(&WriteKey::TicketCreate)
            .is_some_and(|w| w.is_locked())
        {
            self.ticket_form_error =
                Some("上次创建结果未确认，请先刷新对账后再决定重试或放弃。".into());
            cx.notify();
            return;
        }
        let title = self.ticket_title_input.read(cx).value().to_string();
        let prompt = self.ticket_prompt_input.read(cx).value().to_string();
        let cwd = self.ticket_cwd_input.read(cx).value().to_string();
        let target_node = self.ticket_target_node_input.read(cx).value().to_string();
        let agent = self.ticket_agent_choice.clone();
        let model = self.ticket_model_input.read(cx).value().to_string();

        let draft = match build_ticket_draft(&title, &prompt, &cwd, &target_node, &agent, &model) {
            Ok(d) => d,
            Err(err) => {
                self.ticket_form_error = Some(err);
                cx.notify();
                return;
            }
        };
        let resolved = resolve_ticket_target(
            draft.target_node.as_deref(),
            &self.state.nodes,
            self.state.connected_node_id.as_deref(),
        );
        let call_ref = uuid::Uuid::new_v4().to_string();
        match build_ticket_create_request(&draft, call_ref, &resolved) {
            Ok(req) => {
                self.ticket_form_error = None;
                self.queue_write(FrozenWritePayload::TicketCreate(req));
            }
            Err(err) => {
                self.ticket_form_error = Some(err);
            }
        }
        cx.notify();
    }

    pub(crate) fn request_ticket_retry(
        &mut self,
        ticket_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(detail) = self
            .state
            .ticket_details
            .get(&ticket_id)
            .cloned()
            .or_else(|| {
                self.state
                    .selected_ticket
                    .clone()
                    .filter(|d| d.ticket_id == ticket_id)
            })
        {
            if !can_retry_ticket(detail.state) {
                self.notice = Some("仅已结束或已取消的工单支持重试为新工单。".into());
                self.notice_is_error = true;
                cx.notify();
                return;
            }
            self.seed_retry_confirmation(&detail, window, cx);
            return;
        }
        self.pending_retry_fetch_ticket_id = Some(ticket_id.clone());
        let _ = self.tx.send(Command::SelectTicket(ticket_id));
        cx.notify();
    }

    fn seed_retry_confirmation(
        &mut self,
        detail: &TicketDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !can_retry_ticket(detail.state) {
            return;
        }
        let locked = self
            .state
            .writes
            .get(&WriteKey::TicketRetry(detail.ticket_id.clone()))
            .is_some_and(|w| w.is_locked());
        self.retry_confirmation = Some(RetryConfirmation {
            source_ticket_id: detail.ticket_id.clone(),
            agent: if detail.agent.trim().is_empty() {
                DEFAULT_AGENT.into()
            } else {
                detail.agent.clone()
            },
        });
        self.retry_form_error = None;
        if !locked {
            self.retry_title_input
                .update(cx, |s, cx| s.set_value(detail.title.clone(), window, cx));
            self.retry_model_input.update(cx, |s, cx| {
                s.set_value(detail.model.clone().unwrap_or_default(), window, cx)
            });
            self.retry_last_target_node = normalize_optional(&detail.target_node);
            self.retry_target_node_input.update(cx, |s, cx| {
                s.set_value(detail.target_node.clone(), window, cx)
            });
            self.retry_cwd_input
                .update(cx, |s, cx| s.set_value(detail.cwd.clone(), window, cx));
            self.retry_prompt_input
                .update(cx, |s, cx| s.set_value(detail.prompt.clone(), window, cx));
        }
        cx.notify();
    }

    pub(crate) fn submit_retry_confirmation(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.retry_confirmation.as_ref() else {
            return;
        };
        if !self.state.connected {
            self.retry_form_error = Some("当前未连接到个人网络，无法创建重试工单。".into());
            cx.notify();
            return;
        }
        let source_ticket_id = confirm.source_ticket_id.clone();
        if self
            .state
            .writes
            .get(&WriteKey::TicketRetry(source_ticket_id.clone()))
            .is_some_and(|w| w.is_locked())
        {
            self.retry_form_error =
                Some("上次重试结果未确认，请先刷新对账后再决定重试或放弃。".into());
            cx.notify();
            return;
        }
        let agent = confirm.agent.clone();
        let title = self.retry_title_input.read(cx).value().to_string();
        let prompt = self.retry_prompt_input.read(cx).value().to_string();
        let cwd = self.retry_cwd_input.read(cx).value().to_string();
        let target_node = self.retry_target_node_input.read(cx).value().to_string();
        let model = self.retry_model_input.read(cx).value().to_string();

        let draft = match build_ticket_draft(&title, &prompt, &cwd, &target_node, &agent, &model) {
            Ok(d) => d,
            Err(err) => {
                self.retry_form_error = Some(err);
                cx.notify();
                return;
            }
        };
        let resolved = resolve_ticket_target(
            draft.target_node.as_deref(),
            &self.state.nodes,
            self.state.connected_node_id.as_deref(),
        );
        let call_ref = uuid::Uuid::new_v4().to_string();
        match build_ticket_create_request(&draft, call_ref, &resolved) {
            Ok(req) => {
                self.retry_form_error = None;
                self.queue_write(FrozenWritePayload::TicketRetry {
                    source_ticket_id,
                    req,
                });
            }
            Err(err) => {
                self.retry_form_error = Some(err);
            }
        }
        cx.notify();
    }

    pub(crate) fn cancel_ticket(
        &mut self,
        ticket_id: String,
        reason: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.state.connected {
            return;
        }
        if self
            .state
            .writes
            .get(&WriteKey::TicketCancel(ticket_id.clone()))
            .is_some_and(|w| w.is_locked())
        {
            return;
        }
        self.queue_write(FrozenWritePayload::TicketCancel { ticket_id, reason });
        cx.notify();
    }

    pub(crate) fn open_ticket_detail(&mut self, ticket_id: String, cx: &mut Context<Self>) {
        self.route = Route::TicketDetail(ticket_id.clone());
        let _ = self.tx.send(Command::SelectTicket(ticket_id));
        cx.notify();
    }

    pub(crate) fn open_ticket_logs(&mut self, ticket_id: String, cx: &mut Context<Self>) {
        self.route = Route::TicketDetail(ticket_id.clone());
        let _ = self.tx.send(Command::SelectTicket(ticket_id.clone()));
        let _ = self.tx.send(Command::LoadTicketLogs {
            ticket_id,
            tail: true,
        });
        cx.notify();
    }

    pub(crate) fn open_direct_ticket_creator(&mut self, cx: &mut Context<Self>) {
        self.route = Route::Tickets;
        self.ticket_create_open = true;
        self.ticket_form_error = None;
        cx.notify();
    }

    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.route = route;
        cx.notify();
    }

    pub fn send(&mut self, command: Command, _cx: &mut Context<Self>) {
        let _ = self.tx.send(command);
    }

    pub fn configure_fixture(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    pub fn fixture_report(&self, _window: &Window, _cx: &App) -> serde_json::Value {
        serde_json::json!({
            "runtime_ui": "gpui",
            "phase": "ready",
            "route": self.route.title(),
            "bots": self.state.bots.len(),
            "tickets": self.state.tickets.len(),
            "nodes": self.state.nodes.len(),
        })
    }

    pub fn open_notification_route(&mut self, route: &str, cx: &mut Context<Self>) {
        if let Some(tid) = route.strip_prefix("/tickets/")
            && !tid.is_empty()
        {
            self.open_ticket_detail(tid.to_owned(), cx);
            return;
        }
        if route.starts_with("/devices") {
            self.route = Route::Devices;
        } else if route.starts_with("/node") {
            self.route = Route::Node;
        } else if route.starts_with("/tickets") {
            self.route = Route::Tickets;
        } else {
            self.route = Route::Chat;
        }
        cx.notify();
    }

    pub fn accept_join_activation(
        &mut self,
        ticket: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.notice = Some(format!(
            "收到加入邀请（{}）",
            &ticket[..ticket.len().min(12)]
        ));
        self.notice_is_error = false;
        self.route = Route::Devices;
        cx.notify();
        true
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.flush_pending_input_syncs(window, cx);
        let palette = self.palette();

        let nav_items: [(&str, &str, Route); 4] = [
            ("对话", "bot", Route::Chat),
            ("工单", "list-checks", Route::Tickets),
            ("设备与节点", "monitor-smartphone", Route::Devices),
            ("本机节点", "server", Route::Node),
        ];

        let status_color = if self.state.connected {
            palette.success
        } else {
            palette.text_muted
        };

        let mut sidebar = div()
            .flex()
            .flex_col()
            .w(px(208.))
            .h_full()
            .bg(palette.sidebar)
            .border_r_1()
            .border_color(palette.border)
            .p_3()
            .gap_1();

        sidebar = sidebar.child(
            div()
                .pb_3()
                .mb_2()
                .border_b_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .child("Vibeface"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(status_color)
                        .child(self.state.status_label.clone()),
                ),
        );

        for (label, icon, target) in nav_items {
            let active = matches!(
                (&self.route, &target),
                (Route::Chat, Route::Chat)
                    | (Route::Tickets | Route::TicketDetail(_), Route::Tickets)
                    | (Route::Devices, Route::Devices)
                    | (Route::Node, Route::Node)
            );
            let target_click = target.clone();
            sidebar = sidebar.child(
                Button::new(SharedString::from(format!("nav-{icon}")))
                    .label(label)
                    .icon(Icon::default().path(format!("icons/lucide/{icon}.svg")))
                    .ghost()
                    .small()
                    .selected(active)
                    .h(px(34.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate(target_click.clone(), cx);
                    })),
            );
        }

        sidebar = sidebar.child(div().flex_1()).child(
            div()
                .pt_2()
                .border_t_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    Button::new("sidebar-refresh")
                        .label(if self.state.refreshing {
                            "刷新中…"
                        } else {
                            "刷新状态"
                        })
                        .ghost()
                        .small()
                        .disabled(self.state.refreshing)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.send(Command::Refresh, cx);
                        })),
                ),
        );

        let content: AnyElement = match self.route {
            Route::Chat => self.render_chat_view(palette, cx),
            Route::Tickets | Route::TicketDetail(_) => self.render_tickets_view(palette, cx),
            Route::Devices => self.render_devices_view(palette, cx),
            Route::Node => self.render_node_settings_view(palette, cx),
        };

        let mut right = div().flex().flex_col().flex_1().min_w_0().h_full();
        if let Some(note) = self.notice.clone() {
            right = right.child(
                div()
                    .px_4()
                    .py_2()
                    .bg(palette.surface)
                    .border_b_1()
                    .border_color(if self.notice_is_error {
                        palette.danger
                    } else {
                        palette.border
                    })
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(if self.notice_is_error {
                                palette.danger
                            } else {
                                palette.muted
                            })
                            .child(note),
                    )
                    .child(
                        Button::new("dismiss-notice")
                            .label("关闭")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notice = None;
                                this.notice_is_error = false;
                                cx.notify();
                            })),
                    ),
            );
        }
        right = right.children(self.render_recovery_alert(palette, cx));
        right = right.child(div().flex_1().min_h_0().overflow_hidden().child(content));

        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(palette.background)
            .text_color(palette.foreground)
            .child(sidebar)
            .child(right)
    }
}

#[cfg(all(test, feature = "native-ui-tests"))]
mod governance_tests;
