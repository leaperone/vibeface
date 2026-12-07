use crate::views::composer_keys::submit_key;
use crate::{
    theme::Palette,
    theme_tokens,
    ui::*,
    views::{
        backend::{ActiveRecord, Command, Event, HostAction, IdentityAction},
        forms::{Editor, Form},
    },
    widgets::timeline::Timeline,
};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, TextareaState},
    },
    *,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use vibeface_protocol::workspace::{InputIntent, InputTarget, WorkspaceCommand};

struct InputFixture {
    input: Entity<InputState>,
    actions: u64,
    submitted: String,
    _input_events: Subscription,
}
impl InputFixture {
    fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入 native-gpui-fixture 并按 Enter")
        });
        let input_events = cx.subscribe(&input, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && let Some(fixture) = &mut this.fixture
            {
                fixture.submit(cx);
                cx.notify();
            }
        });
        Self {
            input,
            actions: 0,
            submitted: String::new(),
            _input_events: input_events,
        }
    }

    fn submit(&mut self, cx: &App) {
        self.submitted = self.input.read(cx).value().to_string();
        self.actions += 1;
    }
}

pub struct Desktop {
    pub route: Route,
    pub snapshot: Arc<Snapshot>,
    pub timeline: Timeline,
    pub history_list: crate::views::history_view::HistoryList,
    pub composer: Entity<TextareaState>,
    pub memory_editor: Entity<TextareaState>,
    pub bot_request_editor: Entity<TextareaState>,
    pub feedback_editor: Entity<TextareaState>,
    pub bot_request_open: bool,
    pub bot_request_busy: bool,
    pub bot_request_error: Option<String>,
    composer_revision: u64,
    _composer_events: Subscription,
    pending_input: Option<InputAck>,
    pending_business_open: Option<(u64, Option<String>)>,
    startup_local_attempted: bool,
    pub history_query: Entity<InputState>,
    _history_query_events: Subscription,
    pub ai_root_input: Entity<InputState>,
    pub ai_model_input: Entity<InputState>,
    pub ai_execution_input: Entity<InputState>,
    pub ai_workspace_input: Entity<InputState>,
    pub ai_bin_input: Entity<InputState>,
    pub ai_socket_input: Entity<InputState>,
    pub ai_endpoint_url_input: Entity<InputState>,
    pub ai_endpoint_key_input: Entity<InputState>,
    pub ai_endpoint_models_input: Entity<InputState>,
    pub ai_env_input: Entity<InputState>,
    pub ai_env_value_input: Entity<InputState>,
    pub ai_secret_inputs: Vec<Entity<InputState>>,
    pub ai_backup_model_inputs: Vec<Entity<InputState>>,
    pub ai_backup_draft_inputs: BTreeMap<u64, Entity<InputState>>,
    pub ai_backup_draft_next_id: u64,
    pub log_view: crate::views::log_entries::LogViewState,
    pub form: Option<Form>,
    _form_events: Vec<Subscription>,
    pub selected: Option<String>,
    pub target_kind: usize,
    pub selected_target: Option<InputTarget>,
    pub target_revision: Option<u64>,
    pub intent: InputIntent,
    pub attachments: Vec<vibeface_protocol::workspace::Attachment>,
    pub attachment_scope: Option<String>,
    pub dark: bool,
    pub sending: bool,
    pub form_pending: bool,
    pub notifications: std::rc::Rc<std::cell::RefCell<crate::host::platform::Notifications>>,
    notification_seen: NotificationSeen,
    identity_context: Option<(String, String)>,
    record_cache: std::collections::HashMap<String, (String, crate::widgets::markdown::Markdown)>,
    _appearance: Subscription,
    pub credential_scope: String,
    fixture: Option<InputFixture>,
    tx: mpsc::Sender<Command>,
    _events: gpui_kit::Task<()>,
    pub notice: Option<String>,
    pub notice_is_error: bool,
    pub host: Option<crate::host::HostSnapshot>,
    pub detail: Vec<(String, String)>,
    pub ai_settings: crate::views::ai_settings::AiSettingsState,
    pub confirmation: Option<Command>,
    pub quoting: Option<Message>,
    bulk_ignore_armed_at: Option<Instant>,
    pub(crate) pending_action: bool,
    draft_store: crate::views::composer_drafts::DraftStore,
    draft_dir: Option<PathBuf>,
    draft_revision: u64,
    pub(crate) presence_timer: Option<gpui_kit::Task<()>>,
    pub(crate) activity_open: bool,
    pub(crate) activity_unfolded: std::collections::HashSet<String>,
    pub(crate) first_cooperation_seen: bool,
    pub(crate) first_cooperation_visible: bool,
    pub(crate) memory_preference: Option<MemoryPreferenceDraft>,
    pub(crate) memory_saved: Option<SavedMemoryPreference>,
    pub(crate) feedback_draft: Option<crate::views::feedback::FeedbackDraft>,
    pub(crate) feedback_saved: Option<crate::views::feedback::FeedbackSaved>,
    pub(crate) feedback_busy: bool,
    pub(crate) feedback_error: Option<String>,
    pub(crate) feedback_pending_message: Option<String>,
    pub(crate) bot_request_operation: Option<String>,
    pub question_focus: Option<String>,
    /// Per-frame sequence for accessibility node ids of `row` cards; reset at the start of
    /// `render` so ids are unique within a frame and stable while the page layout is unchanged.
    a11y_row_seq: std::cell::Cell<usize>,
}
impl Desktop {
    pub(crate) fn reset_ai_detail_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inputs = [
            &self.ai_execution_input,
            &self.ai_workspace_input,
            &self.ai_bin_input,
            &self.ai_socket_input,
            &self.ai_endpoint_url_input,
            &self.ai_endpoint_key_input,
            &self.ai_endpoint_models_input,
            &self.ai_env_input,
            &self.ai_env_value_input,
        ];
        for input in inputs {
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        for input in &self.ai_secret_inputs {
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
    }

    pub(crate) fn seed_ai_tool_inputs(
        &mut self,
        provider: &vibeface_client::Provider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = crate::views::ai_settings::provider_name(provider);
        let Some(state) = self
            .ai_settings
            .providers
            .iter()
            .find(|state| state.provider == name)
            .cloned()
        else {
            return;
        };
        self.ai_settings.endpoint_protocol =
            state
                .endpoint
                .as_ref()
                .and_then(|endpoint| match endpoint.protocol.as_str() {
                    "anthropic" => Some(vibeface_client::OpencodeProtocol::Anthropic),
                    "openai" => Some(vibeface_client::OpencodeProtocol::Openai),
                    "openai_compatible" => {
                        Some(vibeface_client::OpencodeProtocol::OpenaiCompatible)
                    }
                    _ => None,
                });
        let set = |input: &Entity<InputState>,
                   value: String,
                   window: &mut Window,
                   cx: &mut Context<Self>| {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        };
        set(
            &self.ai_execution_input,
            state.execution_model.clone(),
            window,
            cx,
        );
        set(&self.ai_bin_input, state.bin.clone(), window, cx);
        set(
            &self.ai_workspace_input,
            state.workspace.clone(),
            window,
            cx,
        );
        set(
            &self.ai_socket_input,
            state.socket.clone().unwrap_or_default(),
            window,
            cx,
        );
        if let Some(endpoint) = state.endpoint {
            set(&self.ai_endpoint_url_input, endpoint.base_url, window, cx);
            set(
                &self.ai_endpoint_models_input,
                endpoint.models.join("\n"),
                window,
                cx,
            );
        }
        if let Some(env) = state.env.first() {
            set(&self.ai_env_input, env.name.clone(), window, cx);
        }
    }

    fn sync_ai_backup_inputs(
        &mut self,
        settings: &vibeface_client::NodeSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (index, input) in self.ai_backup_model_inputs.iter().enumerate() {
            let value = settings
                .manager
                .as_ref()
                .and_then(|manager| manager.backup.candidates.get(index))
                .map(|candidate| candidate.model.clone())
                .unwrap_or_default();
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    pub fn new(
        tx: mpsc::Sender<Command>,
        mut events: mpsc::Receiver<Event>,
        mut snapshots: tokio::sync::watch::Receiver<Arc<Snapshot>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let history_query =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索当前读取的历史"));
        let history_events = cx.subscribe(&history_query, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut ai_input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let ai_model_input = ai_input("模型名称");
        let ai_root_input = ai_input("文件夹路径");
        let ai_execution_input = ai_input("自动");
        let ai_workspace_input = ai_input("Bot 运行目录");
        let ai_bin_input = ai_input("程序路径");
        let ai_socket_input = ai_input("本地连接文件的绝对路径");
        let ai_endpoint_url_input = ai_input("Base URL");
        let ai_endpoint_models_input = ai_input("可用模型（每行或逗号分隔）");
        let ai_env_input = ai_input("HTTPS_PROXY");
        let ai_backup_model_inputs = (0..5).map(|_| ai_input("模型名称")).collect();
        drop(ai_input);
        let ai_secret_inputs = (0..12)
            .map(|_| cx.new(|cx| InputState::new(window, cx).placeholder("密钥").masked(true)))
            .collect();
        let ai_endpoint_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("API 密钥")
                .masked(true)
        });
        let ai_env_value_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("变量值")
                .masked(true)
        });
        let log_view = crate::views::log_entries::LogViewState::new(window, cx);
        let composer = cx.new(|cx| {
            // gpui-base 0.9.1 `InputBaseState::enter` (state.rs:2385-2488)
            // emits PressEnter without inserting a newline when submit_on_enter
            // is enabled. IME marked text is handled by the platform before this
            // path, so a composing Enter does not emit PressEnter.
            TextareaState::new(window, cx)
                .placeholder("发消息")
                .submit_on_enter(true)
        });
        let memory_editor = cx.new(|cx| TextareaState::new(window, cx).placeholder("偏好内容"));
        let bot_request_editor =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("修改请求草稿"));
        let feedback_editor = cx.new(|cx| TextareaState::new(window, cx).placeholder("成果反馈"));
        let composer_events = cx.subscribe(&composer, |this, _, event, cx| match event {
            InputEvent::Change => {
                this.composer_revision = this.composer_revision.wrapping_add(1);
                this.schedule_draft_save(cx);
                cx.notify();
            }
            InputEvent::PressEnter { secondary, shift }
                if submit_key(*shift, *secondary, false) =>
            {
                this.send_message(cx)
            }
            _ => {}
        });
        let timeline = Timeline::new();
        timeline
            .list
            .set_scroll_handler(cx.listener(|this, event: &ListScrollEvent, _, cx| {
                this.timeline
                    .prepare_visible(event.visible_range.clone(), cx);
                cx.notify();
            }));
        let appearance = cx.observe_window_appearance(window, |this, window, cx| {
            if this
                .host
                .as_ref()
                .is_none_or(|host| matches!(host.preferences.theme, crate::host::Theme::System))
            {
                this.dark = matches!(
                    window.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                );
                crate::theme::apply(this.dark, window, cx);
                cx.notify();
            }
        });
        let event_task = cx.spawn_in(window, async move |this, cx| {
            let mut snapshots_open = true;
            loop {
                let event = tokio::select! {
                    event = events.recv() => {
                        let Some(event) = event else { break };
                        event
                    },
                    changed = snapshots.changed(), if snapshots_open => {
                        if changed.is_err() {
                            snapshots_open = false;
                            continue;
                        }
                        Event::Snapshot(snapshots.borrow_and_update().clone())
                    }
                };
                let latest = if matches!(&event, Event::Scoped { .. }) {
                    Some(snapshots.borrow_and_update().clone())
                } else {
                    None
                };
                if cx
                    .update(|window, cx| {
                        this.update(cx, |this, cx| {
                            if let Some(latest) = latest {
                                this.receive(Event::Snapshot(latest), window, cx);
                            }
                            this.receive(event, window, cx);
                            cx.notify();
                        })
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            route: Route::Connect,
            snapshot: Arc::new(Snapshot {
                status: "尚未连接。".into(),
                ..Default::default()
            }),
            timeline,
            history_list: crate::views::history_view::HistoryList::new(),
            composer,
            memory_editor,
            bot_request_editor,
            feedback_editor,
            bot_request_open: false,
            bot_request_busy: false,
            bot_request_error: None,
            composer_revision: 0,
            _composer_events: composer_events,
            pending_input: None,
            pending_business_open: None,
            startup_local_attempted: false,
            history_query,
            _history_query_events: history_events,
            ai_root_input,
            ai_model_input,
            ai_execution_input,
            ai_workspace_input,
            ai_bin_input,
            ai_socket_input,
            ai_endpoint_url_input,
            ai_endpoint_key_input,
            ai_endpoint_models_input,
            ai_env_input,
            ai_env_value_input,
            ai_secret_inputs,
            ai_backup_model_inputs,
            ai_backup_draft_inputs: BTreeMap::new(),
            ai_backup_draft_next_id: 0,
            log_view,
            form: None,
            _form_events: Vec::new(),
            selected: None,
            target_kind: 0,
            selected_target: None,
            target_revision: None,
            intent: InputIntent::Continue,
            attachments: vec![],
            attachment_scope: None,
            dark: false,
            sending: false,
            form_pending: false,
            notifications: std::rc::Rc::new(std::cell::RefCell::new(
                crate::host::platform::Notifications::default(),
            )),
            notification_seen: NotificationSeen::default(),
            identity_context: None,
            record_cache: std::collections::HashMap::new(),
            _appearance: appearance,
            credential_scope: String::new(),
            fixture: None,
            tx,
            _events: event_task,
            notice: None,
            notice_is_error: false,
            host: None,
            detail: vec![],
            ai_settings: crate::views::ai_settings::AiSettingsState::default(),
            confirmation: None,
            quoting: None,
            bulk_ignore_armed_at: None,
            pending_action: false,
            draft_store: crate::views::composer_drafts::DraftStore::default(),
            draft_dir: None,
            draft_revision: 0,
            presence_timer: None,
            activity_open: false,
            activity_unfolded: std::collections::HashSet::new(),
            first_cooperation_seen: false,
            first_cooperation_visible: false,
            memory_preference: None,
            memory_saved: None,
            feedback_draft: None,
            feedback_saved: None,
            feedback_busy: false,
            feedback_error: None,
            feedback_pending_message: None,
            bot_request_operation: None,
            question_focus: None,
            a11y_row_seq: std::cell::Cell::new(0),
        }
    }
    fn receive(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let event = match event {
            Event::Scoped {
                generation,
                profile_id,
                event,
            } => {
                if generation != self.snapshot.generation || profile_id != self.snapshot.profile_id
                {
                    return;
                }
                *event
            }
            event => event,
        };
        match event {
            Event::Snapshot(snapshot) => {
                if snapshot.generation < self.snapshot.generation {
                    return;
                }
                let profile_switched = self.snapshot.profile_id.is_some()
                    && self.snapshot.profile_id != snapshot.profile_id;
                if self.snapshot.generation != snapshot.generation
                    || self.snapshot.profile_id != snapshot.profile_id
                    || self.snapshot.network != snapshot.network
                    || self.snapshot.client_id != snapshot.client_id
                {
                    self.pending_input = None;
                    self.sending = false;
                }
                if let Some(scope) = &snapshot.credential_scope {
                    self.credential_scope = scope.clone();
                }
                let identity = snapshot.network.clone().zip(snapshot.client_id.clone());
                let switched = identity.as_ref().is_some_and(|identity| {
                    self.identity_context
                        .as_ref()
                        .is_some_and(|known| known != identity)
                });
                if identity.is_some() {
                    self.identity_context = identity;
                }
                if self.snapshot.generation != snapshot.generation {
                    self.confirmation = None;
                }
                if self.snapshot.network != snapshot.network
                    || self.snapshot.client_id != snapshot.client_id
                {
                    self.notification_seen.clear();
                }
                for note in &snapshot.notifications {
                    if self.notification_seen.record(&note.notification_id)
                        && self.snapshot.synced
                        && self.snapshot.network == snapshot.network
                        && !window.is_window_active()
                    {
                        let enabled = self
                            .host
                            .as_ref()
                            .map(|host| host.preferences.notifications)
                            .unwrap_or(true);
                        let (title, body) =
                            crate::host::platform::system_notification_copy(&note.kind);
                        if let Err(error) = self.notifications.borrow_mut().submit(
                            cx,
                            enabled,
                            title,
                            body,
                            &format!("/notification/{}", note.notification_id),
                        ) {
                            self.notice = Some(format!("系统通知未提交：{error}"));
                        }
                    }
                }
                if snapshot.online && snapshot.synced {
                    self.notification_seen
                        .prune_against(&snapshot.notifications);
                }
                self.prepare_record_cache(&snapshot, cx);
                if self.selected.is_none()
                    && snapshot.cached
                    && let Some(conversation) = &snapshot.conversation.conversation
                {
                    self.selected = Some(conversation.conversation_id.clone());
                    self.route = Route::Chat(conversation.conversation_id.clone());
                    self.attachment_scope = Some(conversation.conversation_id.clone());
                }
                let questions_changed = self.snapshot.questions.len() != snapshot.questions.len()
                    || self.snapshot.questions.iter().zip(&snapshot.questions).any(
                        |(before, after)| {
                            before.question_id != after.question_id
                                || before.answer != after.answer
                                || before.closed != after.closed
                        },
                    );
                let changed = !Arc::ptr_eq(&self.snapshot.conversation, &snapshot.conversation)
                    || questions_changed;
                if changed {
                    let selected =
                        snapshot
                            .conversation
                            .conversation
                            .as_ref()
                            .is_some_and(|conversation| {
                                Some(&conversation.conversation_id) == self.selected.as_ref()
                            });
                    self.timeline.replace(
                        if selected {
                            crate::views::timeline_filter::timeline_rows(
                                &snapshot.conversation.messages,
                                &snapshot.questions,
                                self.selected.as_deref().unwrap_or_default(),
                            )
                        } else {
                            vec![]
                        },
                        cx,
                    );
                }
                self.timeline
                    .update_live(&snapshot.live, self.selected.as_deref(), cx);
                let history_scope_changed = self.snapshot.generation != snapshot.generation;
                self.snapshot = snapshot;
                self.first_cooperation_seen = self.current_first_cooperation_seen();
                self.first_cooperation_visible = self.first_cooperation_eligible();
                self.persist_first_cooperation_visibility();
                self.restore_loaded_draft(window, cx);
                if changed || history_scope_changed {
                    self.prepare_history_list();
                }
                if profile_switched {
                    self.identity_context = None;
                    self.selected = None;
                    self.selected_target = None;
                    self.attachments.clear();
                    self.attachment_scope = None;
                    self.navigate(Route::Connect, cx);
                }
                if switched {
                    self.selected = None;
                    self.selected_target = None;
                    self.attachments.clear();
                    self.attachment_scope = None;
                    self.navigate(Route::Home, cx);
                    self.notice = Some(
                        "个人网络或身份已切换。尚未发送的文字保留在编辑器，请先核对新的目标。"
                            .into(),
                    );
                }
                if self
                    .pending_business_open
                    .as_ref()
                    .is_some_and(|(generation, profile)| {
                        *generation != self.snapshot.generation
                            || *profile != self.snapshot.profile_id
                    })
                {
                    self.pending_business_open = None;
                }
                if self.snapshot.online
                    && self.pending_business_open.take().is_some()
                    && self
                        .host
                        .as_ref()
                        .map(|host| host.preferences.open_business_on_connect)
                        .unwrap_or(true)
                    && self.form.is_none()
                {
                    self.navigate(Route::Home, cx);
                }
            }
            Event::Host(host) => {
                let directory = host.client_storage_dir.clone();
                self.draft_dir = Some(directory.clone());
                cx.spawn_in(window, async move |this, cx| {
                    let loaded = cx
                        .background_executor()
                        .spawn(async move {
                            crate::views::composer_drafts::DraftStore::load(&directory).ok()
                        })
                        .await;
                    if let Some(store) = loaded {
                        let _ = cx.update(|window, cx| {
                            this.update(cx, |this, cx| {
                                this.draft_store = store;
                                this.first_cooperation_seen = this.current_first_cooperation_seen();
                                this.first_cooperation_visible = this.first_cooperation_eligible();
                                this.persist_first_cooperation_visibility();
                                if this.composer_revision == 0
                                    && this.composer.read(cx).value().is_empty()
                                    && let Some(key) = this.draft_key()
                                    && let Some(entry) = this.draft_store.get(&key)
                                {
                                    this.composer.update(cx, |state, cx| {
                                        state.set_value(entry.text.clone(), window, cx);
                                    });
                                }
                            })
                        });
                    }
                })
                .detach();
                self.dark = match host.preferences.theme {
                    crate::host::Theme::Dark => true,
                    crate::host::Theme::Light => false,
                    crate::host::Theme::System => matches!(
                        window.appearance(),
                        WindowAppearance::Dark | WindowAppearance::VibrantDark
                    ),
                };
                crate::theme::apply(self.dark, window, cx);
                self.host = Some(host);
            }
            Event::LocalAutoConnected => {
                if self.route == Route::Connect && self.form.is_none() {
                    if self.snapshot.online
                        && self
                            .host
                            .as_ref()
                            .is_none_or(|host| host.preferences.open_business_on_connect)
                    {
                        self.navigate(Route::Home, cx);
                    } else {
                        self.pending_business_open =
                            Some((self.snapshot.generation, self.snapshot.profile_id.clone()));
                    }
                }
            }
            Event::Notice(notice) => {
                self.pending_action = false;
                self.notice = Some(notice);
                self.notice_is_error = false;
            }
            Event::MemoryReceipt {
                conversation_id,
                memory_id,
                operation_id,
                state,
                result,
            } => {
                if let Some(draft) = self.memory_preference.as_mut()
                    && draft.conversation_id == conversation_id
                    && draft.memory_id == memory_id
                    && draft
                        .pending_operation
                        .as_deref()
                        .is_none_or(|pending| pending == operation_id)
                {
                    let memory_result_state = result
                        .as_ref()
                        .and_then(|value| value.get("state"))
                        .and_then(serde_json::Value::as_str);
                    let recorded =
                        matches!(memory_result_state, Some("applied" | "already_recorded"));
                    let superseded = memory_result_state == Some("superseded");
                    let reconciled = recorded || superseded;
                    draft.pending_operation = (!reconciled).then_some(operation_id.clone());
                    draft.unknown = !reconciled;
                    if let Some(current) = result
                        .as_ref()
                        .and_then(|value| value.get("current"))
                        .filter(|value| !value.is_null())
                        && let Some(metadata) = current.get("metadata")
                        && let (
                            Some(epoch),
                            Some(revision),
                            Some(control_revision),
                            Some(source_event_hash),
                        ) = (
                            metadata.get("epoch").and_then(|value| value.as_u64()),
                            metadata.get("revision").and_then(|value| value.as_str()),
                            metadata
                                .get("control_revision")
                                .and_then(|value| value.as_u64()),
                            metadata
                                .get("source_event_hash")
                                .and_then(|value| value.as_str()),
                        )
                    {
                        draft.result = Some(MemoryReadState {
                            memory_id: memory_id.clone(),
                            text: current
                                .get("text")
                                .and_then(|value| value.as_str().map(ToOwned::to_owned)),
                            metadata: MemoryMetadata {
                                epoch,
                                revision: revision.to_owned(),
                                control_revision,
                                source_event_hash: source_event_hash.to_owned(),
                                user_controlled: metadata
                                    .get("user_controlled")
                                    .and_then(|value| value.as_bool())
                                    .unwrap_or(false),
                            },
                        });
                    }
                    self.notice = Some(match state {
                        vibeface_client::OperationState::Accepted => {
                            if result
                                .as_ref()
                                .and_then(|value| value.get("current"))
                                .is_some_and(|current| {
                                    current.get("text").is_some_and(serde_json::Value::is_null)
                                })
                            {
                                "记忆已删除。".into()
                            } else {
                                "记忆已保存。".into()
                            }
                        }
                        vibeface_client::OperationState::Rejected => {
                            if result
                                .as_ref()
                                .and_then(|value| value.get("state"))
                                .and_then(serde_json::Value::as_str)
                                == Some("superseded")
                            {
                                "这次修改已记录，但已被其他修改替代。草稿已保留。".into()
                            } else {
                                "当前版本与草稿基准不同，草稿已保留。未确认的原操作需等待设备同步确认。".into()
                            }
                        }
                        vibeface_client::OperationState::Unknown => {
                            "草稿已保留，重试会先查询原操作结果。".into()
                        }
                        vibeface_client::OperationState::Prepared
                        | vibeface_client::OperationState::Sending => {
                            "操作已存本机，等待发送。草稿已保留。".into()
                        }
                        vibeface_client::OperationState::ClosedByUser => {
                            "操作已关闭，服务器结果仍未知。草稿已保留。".into()
                        }
                    });
                    let clear_memory_draft = recorded;
                    if clear_memory_draft && let Some(result) = draft.result.clone() {
                        self.memory_saved = Some(SavedMemoryPreference {
                            conversation_id: conversation_id.clone(),
                            message_id: draft.message_id.clone(),
                            memory: result,
                        });
                    }
                    if clear_memory_draft {
                        self.memory_preference = None;
                    }
                }
                self.memory_editor.update(cx, |editor, cx| {
                    editor.set_readonly(
                        self.memory_preference
                            .as_ref()
                            .is_some_and(|draft| draft.pending_operation.is_some()),
                        cx,
                    )
                });
                self.pending_action = false;
                self.notice_is_error = false;
                cx.notify();
            }
            Event::MemoryRead {
                conversation_id,
                memory_id,
                current,
                receipt,
            } => {
                let mut recorded_memory = None;
                let recorded = receipt.as_deref() == Some("recorded");
                let message_id = self
                    .memory_preference
                    .as_ref()
                    .filter(|draft| {
                        draft.conversation_id == conversation_id && draft.memory_id == memory_id
                    })
                    .map(|draft| draft.message_id.clone());
                if let Some(draft) = self.memory_preference.as_mut()
                    && draft.conversation_id == conversation_id
                    && draft.memory_id == memory_id
                {
                    draft.loaded = true;
                    let pending = draft.pending_operation.is_some();
                    if let Some(current) = current.clone() {
                        draft.base = Some(vibeface_client::MemoryBase {
                            epoch: current.metadata.epoch.try_into().unwrap_or(1),
                            version: Some(vibeface_client::MemoryVersion {
                                revision: current.metadata.revision.clone(),
                                control_revision: current
                                    .metadata
                                    .control_revision
                                    .try_into()
                                    .unwrap_or(u32::MAX),
                                source_event_hash: current.metadata.source_event_hash.clone(),
                            }),
                        });
                        if receipt.is_some() {
                            draft.result = Some(current.clone());
                        }
                        if !pending && let Some(text) = current.text {
                            draft.text = text;
                        }
                    } else {
                        draft.base = Some(vibeface_client::MemoryBase {
                            epoch: 1,
                            version: None,
                        });
                    }
                    if matches!(receipt.as_deref(), Some("recorded" | "superseded")) {
                        draft.pending_operation = None;
                        draft.unknown = false;
                        if recorded {
                            recorded_memory = current;
                        }
                    }
                }
                if recorded && let Some(message_id) = message_id {
                    if let Some(memory) = recorded_memory {
                        self.memory_saved = Some(SavedMemoryPreference {
                            conversation_id,
                            message_id,
                            memory,
                        });
                    }
                    self.memory_preference = None;
                }
                self.memory_editor.update(cx, |editor, cx| {
                    editor.set_readonly(
                        self.memory_preference
                            .as_ref()
                            .is_some_and(|draft| draft.pending_operation.is_some()),
                        cx,
                    )
                });
                self.pending_action = false;
                self.notice_is_error = false;
                cx.notify();
            }
            Event::MemoryPending { operation_id, .. } => {
                self.pending_action = false;
                self.notice = Some(format!("记忆操作结果未知，请先查询原回执：{operation_id}"));
                self.notice_is_error = true;
                if let Some(draft) = self.memory_preference.as_mut() {
                    draft.pending_operation = Some(operation_id);
                    draft.unknown = true;
                }
                cx.notify();
            }
            Event::Detail(rows) => self.detail = rows,
            Event::AiRolesRead(roles) => self.ai_settings.apply_roles(roles),
            Event::AiSettingsRead(settings) => {
                self.sync_ai_backup_inputs(&settings, window, cx);
                self.ai_settings.reconcile(settings);
                self.ai_backup_draft_inputs.clear();
                self.pending_action = false;
                self.notice_is_error = false;
            }
            Event::AiToolOpened { provider, advanced } => {
                let selected = self.ai_settings.selected_tool.as_ref().is_some_and(|tool| {
                    tool.provider == crate::views::ai_settings::provider_name(&provider)
                        && tool.advanced == advanced
                });
                if selected {
                    self.seed_ai_tool_inputs(&provider, window, cx);
                }
                self.pending_action = false;
            }
            Event::AiToolClosed => {
                self.reset_ai_detail_inputs(window, cx);
                self.ai_settings.close_tool();
                self.pending_action = false;
            }
            Event::AiProviderRead {
                provider,
                probe,
                value,
            } => {
                self.ai_settings
                    .apply_provider_read(provider, probe, &value);
                self.ai_settings.recompute_multi_tool();
            }
            Event::Logs { records, query } => {
                self.log_view.apply_loaded(records, query);
            }
            Event::CopyText { text, notice } => {
                crate::host::platform::copy_text(cx, text);
                self.notice = Some(notice);
                self.notice_is_error = false;
            }
            Event::Error(error) => {
                self.pending_action = false;
                self.notice = Some(error);
                self.notice_is_error = true;
                self.form_pending = false;
                self.log_view.busy = false;
            }
            Event::Attachments {
                conversation_id,
                attachments,
            } => {
                if self.attachment_scope.as_ref() == Some(&conversation_id) {
                    self.attachments = attachments;
                    let placeholder = if self.attachments.is_empty() {
                        "发消息"
                    } else {
                        "给附件写句说明"
                    };
                    self.composer.update(cx, |state, cx| {
                        state.set_placeholder(placeholder, window, cx);
                    });
                }
            }
            Event::EditForm { editor, values } => self.edit(editor, values, window, cx),
            Event::CopySecret(secret) => {
                crate::host::platform::copy_text(cx, secret.to_string());
                self.notice = Some("新 Token 已复制到系统剪贴板，请妥善保存。".into());
            }
            Event::FormSaved(id) => {
                if self
                    .form
                    .as_ref()
                    .is_some_and(|form| form.submission_id == id)
                {
                    let connected = self.form.as_ref().is_some_and(|form| {
                        matches!(
                            form.editor,
                            Editor::Connect | Editor::ConnectLocal | Editor::Join
                        )
                    });
                    self.form = None;
                    self.form_pending = false;
                    if connected
                        && self.snapshot.online
                        && self
                            .host
                            .as_ref()
                            .map(|host| host.preferences.open_business_on_connect)
                            .unwrap_or(true)
                    {
                        self.navigate(Route::Home, cx);
                    } else if connected && !self.snapshot.cached {
                        self.pending_business_open =
                            Some((self.snapshot.generation, self.snapshot.profile_id.clone()));
                    }
                }
            }
            Event::InputStored(ack) => self.input_stored(ack, window, cx),
            Event::InputFailed { owner, error } => {
                if self
                    .pending_input
                    .as_ref()
                    .and_then(|pending| pending.owner.as_ref())
                    == Some(&owner)
                {
                    self.pending_input = None;
                    self.sending = false;
                    self.notice = Some(error);
                    self.notice_is_error = true;
                }
            }
            Event::BotRequestReceipt {
                operation_id,
                state,
                ..
            } => {
                self.bot_request_busy = false;
                if state == vibeface_client::OperationState::Accepted {
                    self.bot_request_operation = None;
                    self.bot_request_error = None;
                    self.bot_request_open = false;
                    self.bot_request_editor
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    self.notice = Some("修改请求已保存在主聊天，等待 Bot 确认。".into());
                    self.notice_is_error = false;
                } else {
                    self.bot_request_operation = (state
                        != vibeface_client::OperationState::Accepted
                        && state != vibeface_client::OperationState::Rejected)
                        .then_some(operation_id);
                    self.bot_request_error =
                        Some(if state == vibeface_client::OperationState::Unknown {
                            "服务器结果未知，先查询原回执。草稿已保留。".into()
                        } else {
                            "修改请求尚未保存，草稿已保留。".into()
                        });
                    self.notice_is_error = true;
                }
            }
            Event::BotRequestFailed(error) => {
                self.bot_request_busy = false;
                self.bot_request_error = Some(error);
                self.notice_is_error = true;
            }
            Event::FeedbackReceipt {
                operation_id,
                message_id,
                state,
            } => {
                self.feedback_busy = false;
                if state == vibeface_client::OperationState::Accepted {
                    self.feedback_error = None;
                    if let Some(draft) = self.feedback_draft.take() {
                        self.feedback_saved = Some(crate::views::feedback::FeedbackSaved {
                            conversation_id: draft.conversation_id,
                            bot_name: draft.bot_name,
                            message_id: Some(message_id),
                            task_id: match draft.source {
                                crate::views::feedback::FeedbackSource::TaskResult {
                                    task_id,
                                    ..
                                } => Some(task_id),
                                _ => None,
                            },
                        });
                    }
                    self.feedback_pending_message = None;
                    self.feedback_editor
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    self.notice = Some("反馈已保存到主聊天，送达状态请查看原消息。".into());
                    self.notice_is_error = false;
                } else if let Some(draft) = self.feedback_draft.as_mut() {
                    draft.operation_id = (state != vibeface_client::OperationState::Accepted
                        && state != vibeface_client::OperationState::Rejected)
                        .then_some(operation_id);
                    self.feedback_pending_message = Some(message_id);
                    self.feedback_error =
                        Some(if state == vibeface_client::OperationState::Unknown {
                            "服务器结果未知，先查询原回执。草稿已保留。".into()
                        } else {
                            "反馈尚未保存，草稿已保留。".into()
                        });
                }
            }
            Event::FeedbackFailed(error) => {
                self.feedback_busy = false;
                self.feedback_error = Some(error.clone());
                self.notice = Some(error);
                self.notice_is_error = true;
            }
            Event::ShutdownComplete => {
                self.flush_draft();
                cx.quit();
            }
            Event::Scoped { .. } => {}
        }
        self.try_startup_local_connection(window, cx);
        cx.notify();
    }
    pub fn accept_join_activation(
        &mut self,
        ticket: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.form.is_some()
            || self.form_pending
            || self.sending
            || self.confirmation.is_some()
            || self.snapshot.identity_plan.is_some()
            || self.snapshot.identity_busy
        {
            return false;
        }
        self.edit(
            Editor::Join,
            BTreeMap::from([("ticket", ticket)]),
            window,
            cx,
        );
        true
    }
    pub fn configure_fixture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        let fixture = self
            .fixture
            .get_or_insert_with(|| InputFixture::new(window, cx));
        fixture
            .input
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }
    pub fn fixture_report(&self, window: &Window, cx: &App) -> serde_json::Value {
        let (input_text, submitted_text, action_count, focused) =
            self.fixture.as_ref().map_or_else(
                || (String::new(), "", 0, false),
                |fixture| {
                    let input = fixture.input.read(cx);
                    (
                        input.value().to_string(),
                        fixture.submitted.as_str(),
                        fixture.actions,
                        input.focus_handle(cx).is_focused(window),
                    )
                },
            );
        serde_json::json!({"runtime_ui":"gpui","phase":"completed","window_opened":true,"pid":std::process::id(),"node_started":false,"controlled_fixture":true,"input_text":input_text,"submitted_text":submitted_text,"action_count":action_count,"focused":focused,"ime_verified":false})
    }
    fn draft_key(&self) -> Option<String> {
        self.selected.clone().map(|conversation| {
            self.selected_target
                .as_ref()
                .map_or(conversation.clone(), |target| {
                    format!(
                        "{conversation}:{}",
                        serde_json::to_string(target).unwrap_or_default()
                    )
                })
        })
    }

    pub(crate) fn first_cooperation_key(&self) -> Option<String> {
        let network = self.snapshot.network.as_deref()?;
        let device = self.snapshot.client_id.as_deref()?;
        let bot = self.selected_bot()?.bot_id.as_str();
        Some(format!("first-cooperation.{device}.{bot}.{network}"))
    }

    fn current_first_cooperation_seen(&self) -> bool {
        self.first_cooperation_key()
            .is_some_and(|key| self.draft_store.first_cooperation_seen(&key))
    }

    fn first_cooperation_eligible(&self) -> bool {
        self.selected_conversation_loaded()
            && self.snapshot.conversation.messages.is_empty()
            && self.snapshot.conversation.questions.is_empty()
            && self
                .snapshot
                .conversation
                .history
                .get("messages")
                .is_none_or(|coverage| coverage.complete)
            && self.selected_target.is_none()
    }

    fn persist_first_cooperation_visibility(&mut self) {
        if !self.first_cooperation_eligible() || self.first_cooperation_seen {
            return;
        }
        let Some(key) = self.first_cooperation_key() else {
            return;
        };
        if self.draft_store.mark_first_cooperation_seen(key) {
            self.first_cooperation_seen = true;
            if let Some(directory) = self.draft_dir.clone() {
                let store = self.draft_store.clone();
                let _ = std::thread::Builder::new()
                    .name("desktop-cooperation-visible-save".into())
                    .spawn(move || {
                        let _ = store.save(&directory);
                    });
            }
        }
    }

    pub(crate) fn dismiss_first_cooperation(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.first_cooperation_key()
            && self.draft_store.mark_first_cooperation_seen(key)
        {
            self.first_cooperation_seen = true;
            if let Some(directory) = self.draft_dir.clone() {
                let store = self.draft_store.clone();
                let _ = std::thread::Builder::new()
                    .name("desktop-cooperation-save".into())
                    .spawn(move || {
                        let _ = store.save(&directory);
                    });
            }
        }
        cx.notify();
    }

    pub(crate) fn restore_loaded_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer.read(cx).value().is_empty() {
            return;
        }
        let Some(key) = self.draft_key() else { return };
        let Some(entry) = self.draft_store.get(&key).cloned() else {
            return;
        };
        self.composer.update(cx, |state, cx| {
            state.set_value(entry.text, window, cx);
        });
    }

    pub(crate) fn schedule_draft_save(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.draft_key() else { return };
        let _ = self.draft_store.get(&key);
        let text = self.composer.read(cx).value().to_string();
        self.draft_store
            .set(key, text, vibeface_protocol::now_ms() as i64);
        self.draft_revision = self.draft_revision.wrapping_add(1);
        let revision = self.draft_revision;
        let Some(directory) = self.draft_dir.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |this, _| {
                if this.draft_revision == revision {
                    let store = this.draft_store.clone();
                    let _ = std::thread::Builder::new()
                        .name("desktop-draft-save".into())
                        .spawn(move || {
                            let _ = store.save(&directory);
                        });
                }
            });
        })
        .detach();
    }

    fn flush_draft(&self) {
        let Some(directory) = self.draft_dir.clone() else {
            return;
        };
        let _ = self.draft_store.save(&directory);
    }

    pub fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        self.enqueue(command, cx);
    }
    fn enqueue(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        if matches!(command, Command::IgnoreQuestions(_))
            && let Some(armed) = self.bulk_ignore_armed_at
            && armed.elapsed().as_millis() < 400
        {
            self.notice = Some("请稍等再确认忽略，避免重复点击。".into());
            cx.notify();
            return false;
        }
        self.confirmation = None;
        self.bulk_ignore_armed_at = None;
        if matches!(
            command,
            Command::IgnoreQuestions(_)
                | Command::DismissQuestions(_)
                | Command::AckNotifications(_)
                | Command::QueryInput(_)
                | Command::RetryInput(_)
                | Command::ReleaseInput(_)
                | Command::ReadMemory { .. }
                | Command::MemoryControl { .. }
        ) {
            self.pending_action = true;
        }
        let form_id = match &command {
            Command::Save { values, .. } => values.get("_submission_id").cloned(),
            _ => None,
        };
        if matches!(command, Command::BotRequest { .. }) {
            self.bot_request_busy = true;
            self.bot_request_error = None;
        }
        let command = if command.requires_session() {
            Command::Scoped {
                generation: self.snapshot.generation,
                command: Box::new(command),
            }
        } else {
            command
        };
        if self.tx.try_send(command).is_err() {
            self.pending_action = false;
            self.bot_request_busy = false;
            self.notice = Some("操作队列已满，请等待当前操作完成后重试。".into());
            if self
                .form
                .as_ref()
                .is_some_and(|form| Some(&form.submission_id) == form_id.as_ref())
            {
                self.form_pending = false;
            }
            cx.notify();
            return false;
        }
        cx.notify();
        true
    }
    pub(crate) fn send_composer_input(
        &mut self,
        conversation_id: String,
        draft: ComposerDraft,
        cx: &mut Context<Self>,
    ) {
        if self.pending_input.is_some() {
            return;
        }
        let owner = ComposerOwner {
            token: uuid::Uuid::new_v4().to_string(),
            generation: self.snapshot.generation,
            profile_id: self.snapshot.profile_id.clone(),
            network: self.snapshot.network.clone(),
            client_id: self.snapshot.client_id.clone(),
            route: self.route.clone(),
            view_conversation: self.selected.clone(),
            editor_revision: self.composer_revision,
            target_kind: self.target_kind,
            selected_target: self.selected_target.clone(),
            target_revision: self.target_revision,
            attachment_scope: self.attachment_scope.clone(),
        };
        let ack = InputAck {
            owner: Some(owner.clone()),
            conversation_id: conversation_id.clone(),
            draft: draft.clone(),
        };
        if self.enqueue(
            Command::Input {
                conversation_id,
                draft,
                owner: Some(owner),
            },
            cx,
        ) {
            self.pending_input = Some(ack);
            self.sending = true;
            cx.notify();
        }
    }
    fn input_stored(&mut self, ack: InputAck, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_input.as_ref() != Some(&ack) {
            return;
        }
        let Some(owner) = ack.owner.as_ref() else {
            return;
        };
        let unchanged = owner.generation == self.snapshot.generation
            && owner.profile_id == self.snapshot.profile_id
            && owner.network == self.snapshot.network
            && owner.client_id == self.snapshot.client_id
            && owner.route == self.route
            && owner.view_conversation == self.selected
            && owner.editor_revision == self.composer_revision
            && owner.target_kind == self.target_kind
            && owner.selected_target == self.selected_target
            && owner.target_revision == self.target_revision
            && owner.attachment_scope == self.attachment_scope
            && ack.draft.intent
                == crate::views::prompt::prompt_intent(self.composer.read(cx).value().as_str())
            && ack.draft.text == self.composer.read(cx).value().as_str()
            && ack.draft.quotes.as_deref()
                == self
                    .quoting
                    .as_ref()
                    .map(|message| message.message_id.as_str())
            && ack.draft.attachments == self.attachments;
        self.pending_input = None;
        self.sending = false;
        if unchanged {
            self.composer
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.schedule_draft_save(cx);
            self.attachments.clear();
            self.composer.update(cx, |state, cx| {
                state.set_placeholder("发消息", window, cx);
            });
            self.quoting = None;
        } else {
            self.notice = Some("原输入已存本机，编辑器中的修改已保留。".into());
        }
    }
    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.pending_business_open = None;
        self.form = None;
        self.form_pending = false;
        self.send(
            Command::WatchRecord(match &route {
                Route::Work {
                    conversation_id,
                    work_id,
                } => ActiveRecord::Work {
                    conversation_id: conversation_id.clone(),
                    work_id: work_id.clone(),
                },
                Route::Channel(id) => ActiveRecord::Channel(id.clone()),
                Route::Task(id) => ActiveRecord::Task(id.clone()),
                _ => ActiveRecord::None,
            }),
            cx,
        );
        self.selected_target = None;
        self.target_revision = None;
        self.question_focus = None;
        self.confirmation = None;
        self.detail.clear();
        match &route {
            Route::Chat(id) => {
                self.activity_open = false;
                self.activity_unfolded.clear();
                let rows = if self
                    .snapshot
                    .conversation
                    .conversation
                    .as_ref()
                    .is_some_and(|conversation| conversation.conversation_id == *id)
                {
                    crate::views::timeline_filter::timeline_rows(
                        &self.snapshot.conversation.messages,
                        &self.snapshot.questions,
                        id,
                    )
                } else {
                    vec![]
                };
                self.timeline.replace(rows, cx);
                self.selected = Some(id.clone());
                self.first_cooperation_seen = self.current_first_cooperation_seen();
                self.first_cooperation_visible = self.first_cooperation_eligible();
                self.persist_first_cooperation_visibility();
                self.attachment_scope = Some(id.clone());
                self.attachments.clear();
                self.send(Command::SelectAttachmentScope(id.clone()), cx);
                self.send(Command::Conversation(id.clone()), cx);
                if let Some(target) = self
                    .selected_target
                    .clone()
                    .filter(|target| matches!(target, InputTarget::Routine { .. }))
                    && let Some(note) = self.snapshot.notifications.iter().find(|note| {
                        note.conversation_id == *id && note.target.as_ref() == Some(&target)
                    })
                {
                    self.send(
                        Command::ReadNotificationRecord {
                            notification_id: note.notification_id.clone(),
                            conversation_id: id.clone(),
                            target,
                        },
                        cx,
                    );
                }
            }
            Route::Task(task_id) => {
                self.send(
                    Command::History {
                        task_id: Some(task_id.clone()),
                        channel_id: None,
                    },
                    cx,
                );
            }
            Route::Work {
                conversation_id,
                work_id,
            } => {
                self.selected = Some(conversation_id.clone());
                let target = InputTarget::Work {
                    work_id: work_id.clone(),
                };
                let scope =
                    crate::views::channels::record_attachment_scope(conversation_id, &target);
                self.attachment_scope = Some(scope.clone());
                self.attachments.clear();
                self.send(Command::SelectAttachmentScope(scope), cx);
                self.send(Command::Conversation(conversation_id.clone()), cx);
                self.send(
                    Command::WorkDetail {
                        conversation_id: conversation_id.clone(),
                        work_id: work_id.clone(),
                    },
                    cx,
                );
            }
            Route::Channel(channel_id) => {
                let coordinator = self
                    .snapshot
                    .channels
                    .iter()
                    .find(|channel| &channel.channel_id == channel_id)
                    .and_then(|channel| {
                        self.snapshot
                            .bots
                            .iter()
                            .find(|bot| bot.bot_id == channel.coordinator_bot)
                    })
                    .cloned();
                if let Some(bot) = coordinator {
                    self.selected = Some(bot.conversation_id.clone());
                    let target = InputTarget::ChannelMember {
                        channel_id: channel_id.clone(),
                        bot_id: bot.bot_id,
                    };
                    let scope = crate::views::channels::record_attachment_scope(
                        &bot.conversation_id,
                        &target,
                    );
                    self.selected_target = Some(target);
                    self.attachment_scope = Some(scope.clone());
                    self.attachments.clear();
                    self.send(Command::SelectAttachmentScope(scope), cx);
                }
                self.send(
                    Command::History {
                        channel_id: Some(channel_id.clone()),
                        task_id: None,
                    },
                    cx,
                );
            }
            Route::Devices => {
                if self.snapshot.online && !self.snapshot.local_session {
                    self.send(Command::Identity(IdentityAction::Directory), cx);
                }
                if self.snapshot.can_configure {
                    self.send(Command::ReadTriage, cx);
                    self.send(Command::AiReadSettings, cx);
                }
            }
            Route::Node
                if self.host.as_ref().is_some_and(|host| {
                    host.discovery_state != crate::host::DiscoveryState::Scanning
                }) =>
            {
                self.send(Command::Host(HostAction::Refresh), cx);
                if self.snapshot.can_configure || self.snapshot.can_configure_owner {
                    self.send(Command::AiReadSettings, cx);
                }
            }
            Route::Logs => self.load_logs(cx),
            Route::Transfers => self.send(Command::Transfers, cx),
            _ => {}
        }
        self.route = route;
        self.prepare_history_list();
        cx.notify();
    }

    fn prepare_record_cache(&mut self, snapshot: &Snapshot, cx: &mut App) {
        let work_changed = match (&self.snapshot.work_detail, &snapshot.work_detail) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        let history_changed = match (&self.snapshot.channel_history, &snapshot.channel_history) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        let artifact_changed = match (&self.snapshot.artifact_preview, &snapshot.artifact_preview) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        if !work_changed && !history_changed && !artifact_changed {
            return;
        }
        let mut texts = Vec::<(String, String)>::new();
        if let Some(detail) = &snapshot.work_detail {
            let work = &detail.work;
            for (key, text) in [
                ("result", &work.result_text),
                ("summary", &work.summary),
                ("prompt", &work.prompt),
            ] {
                texts.push((format!("work:{}:{key}", work.work_id), text.clone()));
            }
        }
        if let Some(history) = &snapshot.channel_history {
            for event in &history.events {
                let text = match &event.body {
                    crate::views::records::HistoryBody::InputPosted { input } => input.text.clone(),
                    crate::views::records::HistoryBody::MessagePosted { text, .. } => text.clone(),
                    crate::views::records::HistoryBody::WorkDispatched { prompt, .. } => {
                        prompt.clone()
                    }
                    crate::views::records::HistoryBody::WorkProgress { summary, .. } => {
                        summary.clone()
                    }
                    crate::views::records::HistoryBody::WorkFinished { result_text, .. } => {
                        result_text.clone()
                    }
                    crate::views::records::HistoryBody::WorkspaceCommanded {
                        command: WorkspaceCommand::PostChannelMessage { text, .. },
                        ..
                    } => text.clone(),
                    crate::views::records::HistoryBody::WorkspaceCommanded {
                        command: WorkspaceCommand::AssignmentProgress { result, .. },
                        ..
                    } => result.clone().unwrap_or_default(),
                    _ => String::new(),
                };
                texts.push((format!("history:{}:body", event.event_hash), text));
            }
        }
        if let Some(page) = &snapshot.artifact_preview {
            texts.push((
                format!("artifact:{}:{}", page.file.hash, page.offset),
                page.text.clone(),
            ));
        }
        let keys = texts
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<std::collections::HashSet<_>>();
        self.record_cache.retain(|key, _| keys.contains(key));
        for (key, text) in texts {
            if let Some((old, state)) = self.record_cache.get_mut(&key) {
                if old != &text {
                    state.replace(&text, cx);
                    *old = text;
                }
            } else {
                let state = crate::widgets::markdown::Markdown::new(&text, cx);
                self.record_cache.insert(key, (text, state));
            }
        }
    }
    pub(crate) fn record_text(&self, key: &str, text: &str) -> AnyElement {
        if let Some((_, state)) = self.record_cache.get(key) {
            state.render().into_any_element()
        } else {
            div().child(text.to_owned()).into_any_element()
        }
    }
    pub fn open_notification_route(&mut self, route: &str, cx: &mut Context<Self>) {
        let Some(id) = route.strip_prefix("/notification/") else {
            return;
        };
        let Some(note) = self
            .snapshot
            .notifications
            .iter()
            .find(|note| note.notification_id == id)
            .cloned()
        else {
            self.notice = Some("通知已更新，请查看任务页的待处理。".into());
            self.navigate(Route::Tasks, cx);
            return;
        };
        let conversation_id = note.conversation_id.clone();
        self.navigate(Route::Chat(conversation_id.clone()), cx);
        self.question_focus = note.focus.filter(|focus| focus.starts_with("question:"));
        if let Some(target) = note.target {
            self.target_kind = match target {
                InputTarget::BotMain { .. } => 0,
                InputTarget::Task { .. } => 1,
                InputTarget::Work { .. } => 2,
                InputTarget::Routine { .. } => 3,
                InputTarget::ChannelMember { .. } => 4,
                InputTarget::ChannelTask { .. } => 5,
            };
            self.target_revision = match &target {
                InputTarget::Task { task_id } | InputTarget::ChannelTask { task_id, .. } => self
                    .snapshot
                    .tasks
                    .iter()
                    .find(|task| &task.task_id == task_id)
                    .map(|task| task.revision),
                _ => None,
            };
            self.selected_target = Some(target);
            if let Some(target) = self
                .selected_target
                .clone()
                .filter(|target| matches!(target, InputTarget::Routine { .. }))
            {
                self.send(
                    Command::ReadNotificationRecord {
                        notification_id: note.notification_id,
                        conversation_id,
                        target,
                    },
                    cx,
                );
            }
        }
        cx.notify();
    }
    pub fn edit(
        &mut self,
        editor: Editor,
        values: BTreeMap<&str, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_business_open = None;
        if let Editor::ChannelPost(channel_id) = &editor {
            let scope = format!("channel-post:{channel_id}");
            self.attachment_scope = Some(scope.clone());
            self.attachments.clear();
            self.send(Command::SelectAttachmentScope(scope), cx);
        }
        let form = Form::new(editor, values, self.snapshot.generation, window, cx);
        self._form_events.clear();
        if matches!(form.editor, Editor::OpencodeEndpoint) {
            for field in &form.fields {
                let sub = match &field.control {
                    crate::views::forms::FieldControl::SingleLine(state) => {
                        cx.subscribe(state, |_, _, event, cx| {
                            if matches!(event, InputEvent::Change) {
                                cx.notify();
                            }
                        })
                    }
                    crate::views::forms::FieldControl::MultiLine(state) => {
                        cx.subscribe(state, |_, _, event, cx| {
                            if matches!(event, InputEvent::Change) {
                                cx.notify();
                            }
                        })
                    }
                };
                self._form_events.push(sub);
            }
        }
        self.form = Some(form);
        self.form_pending = false;
        self.notice = None;
        cx.notify();
    }
    pub(crate) fn same_view_scope(&self, generation: u64, network: &Option<String>) -> bool {
        self.snapshot.generation == generation && &self.snapshot.network == network
    }
    pub(crate) fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Button {
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        Button::new(id)
            .label(label)
            .w_auto()
            .disabled(self.pending_action || !command.available(&self.snapshot))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.same_view_scope(generation, &network) {
                    this.notice = Some("连接已切换，请从当前页面重新操作。".into());
                    cx.notify();
                    return;
                }
                this.send(command.clone(), cx)
            }))
    }
    pub(crate) fn nav(
        &self,
        id: &'static str,
        label: &'static str,
        route: Route,
        cx: &mut Context<Self>,
    ) -> Button {
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        Button::new(id)
            .label(label)
            .ghost()
            .small()
            .w_auto()
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.same_view_scope(generation, &network) {
                    this.navigate(route.clone(), cx)
                }
            }))
    }
    pub(crate) fn open_editor(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        editor: Editor,
        values: BTreeMap<&'static str, String>,
        cx: &mut Context<Self>,
    ) -> Button {
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        Button::new(id)
            .label(label)
            .w_auto()
            .disabled(editor.needs_node_operator() && !self.snapshot.can_configure)
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.same_view_scope(generation, &network) {
                    this.edit(editor.clone(), values.clone(), window, cx)
                }
            }))
    }
    pub(crate) fn ask(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Button {
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        Button::new(id)
            .label(label)
            .danger()
            .w_auto()
            .disabled(self.pending_action || !command.available(&self.snapshot))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.same_view_scope(generation, &network) {
                    if matches!(command, Command::IgnoreQuestions(_))
                        && let Some(armed) = this.bulk_ignore_armed_at
                    {
                        if armed.elapsed().as_millis() < 400 {
                            this.notice = Some("请稍等再确认忽略，避免重复点击。".into());
                            cx.notify();
                            return;
                        }
                        this.bulk_ignore_armed_at = None;
                    }
                    this.confirmation = Some(command.clone());
                    if matches!(command, Command::IgnoreQuestions(_)) {
                        this.bulk_ignore_armed_at = Some(Instant::now());
                    }
                    cx.notify();
                }
            }))
    }

    pub(crate) fn profile_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut page = div()
            .flex()
            .flex_col()
            .items_start()
            .w_full()
            .gap_3()
            .child(self.row(
                "个人网络档案",
                "每个档案独立保存身份与待发记录。这里的网络信息是历史提示，连接时仍会重新验证。",
            ));
        for profile in &self.snapshot.profiles {
            let selected = self.snapshot.profile_id.as_deref() == Some(profile.id.as_str());
            let mut row = self.row(
                profile.label.clone(),
                profile
                    .hints
                    .network
                    .clone()
                    .unwrap_or_else(|| "尚未验证网络".into()),
            );
            if selected {
                row = row.child("当前档案");
            } else {
                row = row.child(self.ask(
                    SharedString::from(format!("switch-profile-{}", profile.id.as_str())),
                    "明确切换到此档案",
                    Command::SwitchProfile(profile.id.as_str().into()),
                    cx,
                ));
            }
            page = page.child(row);
        }
        page.child(self.open_editor(
            "create-profile",
            "创建独立档案，保留原身份",
            Editor::CreateProfile,
            BTreeMap::new(),
            cx,
        ))
        .into_any_element()
    }
    pub(crate) fn selected_conversation_loaded(&self) -> bool {
        self.snapshot
            .conversation
            .conversation
            .as_ref()
            .is_some_and(|conversation| {
                Some(&conversation.conversation_id) == self.selected.as_ref()
            })
    }
    pub(crate) fn selected_bot(&self) -> Option<&Bot> {
        self.snapshot
            .bots
            .iter()
            .find(|b| Some(&b.conversation_id) == self.selected.as_ref())
    }
    pub(crate) fn conversation_id(&self) -> Option<String> {
        self.selected.clone()
    }
    pub(crate) fn enqueue_form(
        &mut self,
        editor: Editor,
        values: BTreeMap<String, String>,
        conversation_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let submission_id = values.get("_submission_id").cloned();
        if !self.enqueue(
            Command::Save {
                editor,
                values,
                conversation_id,
            },
            cx,
        ) {
            return false;
        }
        if let Some(form) = self
            .form
            .as_ref()
            .filter(|form| Some(&form.submission_id) == submission_id.as_ref())
        {
            for field in &form.fields {
                if ["unlock_password", "password", "ticket", "token", "api_key"]
                    .contains(&field.key)
                {
                    field.control.set_value("", window, cx);
                }
            }
        }
        true
    }
    fn try_startup_local_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.startup_local_attempted {
            return;
        }
        let Some(host) = self.host.as_ref() else {
            return;
        };
        if host.discovery_state == crate::host::DiscoveryState::Scanning {
            return;
        }
        let Some(profile_id) = self.snapshot.profile_id.clone() else {
            return;
        };
        self.startup_local_attempted = true;
        let Some(identity) = host.selected.clone() else {
            return;
        };
        if self.credential_scope.is_empty()
            || self.route != Route::Connect
            || self.form.is_some()
            || self.snapshot.client_id.is_some()
        {
            return;
        }
        let generation = self.snapshot.generation;
        let scope = self.credential_scope.clone();
        let read = cx.read_credentials(&scope);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some((user, bytes))) = read.await else {
                return;
            };
            if user != "client-key" {
                return;
            }
            let Ok(passphrase) = String::from_utf8(bytes) else {
                return;
            };
            let passphrase = zeroize::Zeroizing::new(passphrase);
            let _ = cx.update(|_, cx| {
                this.update(cx, |this, cx| {
                    if this.route == Route::Connect
                        && this.form.is_none()
                        && this.credential_scope == scope
                        && this.snapshot.generation == generation
                        && this.snapshot.profile_id.as_deref() == Some(profile_id.as_str())
                    {
                        this.send(
                            Command::ConnectRememberedLocal {
                                profile_id,
                                generation,
                                identity,
                                passphrase,
                            },
                            cx,
                        );
                    }
                })
            });
        })
        .detach();
    }

    pub(crate) fn finish_credential_save(
        &mut self,
        command: Command,
        unlocked: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Command::Save {
            editor,
            mut values,
            conversation_id,
        } = command
        else {
            unreachable!("credential completion requires its original save command")
        };
        if !self
            .form
            .as_ref()
            .is_some_and(|form| Some(&form.submission_id) == values.get("_submission_id"))
        {
            return false;
        }
        match unlocked {
            Ok(passphrase) => {
                values.insert("passphrase".into(), passphrase);
                self.enqueue_form(editor, values, conversation_id, window, cx)
            }
            Err(error) => {
                self.form_pending = false;
                self.notice = Some(error);
                cx.notify();
                false
            }
        }
    }
    pub(crate) fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form_pending {
            return;
        }
        let Some(form) = &self.form else {
            return;
        };
        if form.generation != self.snapshot.generation
            && !matches!(
                &form.editor,
                Editor::Connect
                    | Editor::ConnectLocal
                    | Editor::CreateNetwork
                    | Editor::Join
                    | Editor::Recovery
            )
        {
            self.notice =
                Some("连接已切换，原表单保留在这里供你核对。请从当前页面重新打开后提交。".into());
            cx.notify();
            return;
        }
        let mut values = form.values(cx);
        let editor = form.editor.clone();
        if matches!(editor, Editor::ConnectLocal)
            && let Some(profile_id) = &self.snapshot.profile_id
        {
            values.insert("_local_profile_id".into(), profile_id.clone());
        }
        let conversation_id = self.conversation_id();
        self.form_pending = true;
        if !matches!(
            &editor,
            Editor::Connect
                | Editor::ConnectLocal
                | Editor::CreateNetwork
                | Editor::Join
                | Editor::Recovery
        ) {
            self.enqueue_form(editor, values, conversation_id, window, cx);
            return;
        }
        let unlock_mode = values.get("unlock_mode").cloned().unwrap_or_default();
        if unlock_mode == "manual" {
            let passphrase = values.remove("unlock_password").unwrap_or_default();
            if passphrase.chars().count() < 8 {
                self.form_pending = false;
                self.notice =
                    Some("设备解锁口令至少需要8个字符，身份会封存加密，口令不会写入设置。".into());
                cx.notify();
                return;
            }
            values.insert("passphrase".into(), passphrase);
            self.enqueue_form(editor, values, conversation_id, window, cx);
            return;
        }
        if !unlock_mode.is_empty() && unlock_mode != "vault" {
            self.form_pending = false;
            self.notice = Some("设备解锁方式须为 vault 或 manual。".into());
            cx.notify();
            return;
        }
        let scope = self.credential_scope.clone();
        if scope.is_empty() {
            self.form_pending = false;
            self.notice = Some("个人网络档案尚未安全读取，未创建或解锁身份。".into());
            cx.notify();
            return;
        }
        let read = cx.read_credentials(&scope);
        cx.spawn_in(window,async move|this,cx| {
            let unlocked:Result<String,String>=async {
                let record=read.await.map_err(|_|"无法读取系统安全存储，身份保持锁定。".to_owned())?;
                if let Some((_,bytes))=record {
                    return String::from_utf8(bytes).map_err(|_|"系统凭证记录无效，身份保持锁定。".to_owned());
                }
                let value=format!("{}{}",uuid::Uuid::new_v4(),uuid::Uuid::new_v4());
                let write=cx.update(|_,cx|cx.write_credentials(&scope,"client-key",value.as_bytes())).map_err(|_|"窗口已关闭，未创建身份。".to_owned())?;
                write.await.map_err(|_|"系统安全存储不可用，未创建或解锁身份。可明确选择 manual 使用加密口令。".to_owned())?;
                let verify=cx.update(|_,cx|cx.read_credentials(&scope)).map_err(|_|"窗口已关闭，未创建身份。".to_owned())?;
                if !matches!(verify.await,Ok(Some((ref user,ref bytes)))if user=="client-key"&&bytes.as_slice()==value.as_bytes()) {
                    return Err("系统安全存储未能读回刚保存的凭证，未创建身份。可明确选择 manual 使用加密口令解锁。".into());
                }
                Ok(value)
            }.await;
            let _=cx.update(|window,cx|this.update(cx,|this,cx| {
                this.finish_credential_save(Command::Save { editor,values,conversation_id },unlocked,window,cx);
            }));
        }).detach();
    }

    pub(crate) fn send_message(&mut self, cx: &mut Context<Self>) {
        let Some(bot) = self.selected_bot() else {
            self.notice = Some("请先选择 Bot。".into());
            return;
        };
        let bot_id = bot.bot_id.clone();
        if self.target_kind != 0 && self.selected_target.is_none() {
            self.notice = Some("请明确选择消息目标。".into());
            return;
        }
        let target = self
            .selected_target
            .clone()
            .unwrap_or(InputTarget::BotMain { bot_id });
        let id = match target_conversation(&target, &self.snapshot, self.selected.as_deref()) {
            Ok(id) => id,
            Err(error) => {
                self.notice = Some(error.to_string());
                return;
            }
        };
        let draft = ComposerDraft {
            target,
            intent: crate::views::prompt::prompt_intent(self.composer.read(cx).value().as_str()),
            text: self.composer.read(cx).value().to_string(),
            attachments: self.attachments.clone(),
            expected_revision: self.target_revision,
            quotes: self
                .quoting
                .as_ref()
                .map(|message| message.message_id.clone()),
        };
        if let Err(error) = draft.validate() {
            self.notice = Some(error);
            return;
        }
        self.send_composer_input(id, draft, cx);
    }

    #[allow(dead_code)]
    pub(crate) fn fill_composer(
        &mut self,
        conversation_id: String,
        target: InputTarget,
        revision: Option<u64>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = Some(conversation_id);
        self.selected_target = Some(target);
        self.target_revision = revision;
        self.target_kind = 0;
        self.intent = InputIntent::Continue;
        self.attachments.clear();
        self.quoting = None;
        self.composer.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.focus(window, cx);
        });
        self.composer_revision = self.composer_revision.wrapping_add(1);
        self.schedule_draft_save(cx);
        cx.notify();
    }
    fn shell_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette();
        let mut side = div()
            .w(px(240.))
            .h_full()
            .relative()
            .flex_none()
            .bg(p.sidebar)
            .border_r_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .gap_0()
            .child(
                div()
                    .h(px(52.))
                    .pl(px(18.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .size(px(28.))
                            .rounded(px(9.))
                            .bg(p.foreground)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                svg()
                                    .path("icons/mark-glyph.svg")
                                    .size(px(16.))
                                    .text_color(p.background),
                            ),
                    )
                    .child(
                        div()
                            .font_family("Inter")
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Vibeface"),
                    ),
            );
        side = side.child(
            div()
                .id("sidebar-nav")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(12.))
                .pt(px(4.))
                .pb(px(8.))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(1.))
                .children([
                    self.sidebar_nav("home", "Bot", Route::Home, "bot", cx),
                    self.sidebar_nav("tasks", "任务", Route::Tasks, "list-checks", cx),
                    self.sidebar_nav("channels", "频道", Route::Channels, "hash", cx),
                    self.sidebar_nav("memory", "记忆", Route::Memory, "brain", cx),
                    self.sidebar_nav("schedules", "计划", Route::Schedules, "calendar-clock", cx),
                    self.sidebar_nav("devices", "设备", Route::Devices, "monitor-smartphone", cx),
                ]),
        );
        side = side.child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .bg(p.sidebar)
                .h(px(176.))
                .px(px(12.))
                .pb(px(8.))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(1.))
                .child(
                    div()
                        .h(px(32.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(
                            div()
                                .size(px(6.))
                                .rounded(px(theme_tokens::RADIUS_PILL))
                                .bg(if self.snapshot.online {
                                    p.success
                                } else {
                                    p.text_muted
                                }),
                        )
                        .child(if self.snapshot.online {
                            "网络在线"
                        } else {
                            "未连接"
                        }),
                )
                .child(self.sidebar_nav("connect", "连接", Route::Connect, "plug", cx))
                .child(self.sidebar_nav("node", "本机 Node", Route::Node, "server", cx))
                .child(self.sidebar_nav("settings", "设置", Route::Settings, "settings", cx)),
        );
        side.into_any_element()
    }
    fn sidebar_nav(
        &self,
        id: &'static str,
        label: &'static str,
        route: Route,
        icon: &'static str,
        cx: &mut Context<Self>,
    ) -> Button {
        let active = self.route == route;
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        Button::new(id)
            .label(label)
            .icon(gpui_kit::component::Icon::default().path(format!("icons/lucide/{icon}.svg")))
            .ghost()
            .small()
            .selected(active)
            .h(px(32.))
            .px(px(10.))
            .rounded(px(8.))
            .justify_start()
            .gap(px(10.))
            .font_family("Inter")
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.same_view_scope(generation, &network) {
                    this.navigate(route.clone(), cx)
                }
            }))
    }
    pub(crate) fn palette(&self) -> Palette {
        if self.dark {
            Palette::dark()
        } else {
            Palette::light()
        }
    }
    pub(crate) fn row(
        &self,
        title: impl Into<SharedString>,
        subtitle: impl Into<SharedString>,
    ) -> Div {
        let title: SharedString = title.into();
        let subtitle: SharedString = subtitle.into();
        let seq = self.a11y_row_seq.get();
        self.a11y_row_seq.set(seq + 1);
        div()
            .flex()
            .flex_col()
            .items_start()
            .w_full()
            .gap_2()
            .p_5()
            .max_w(px(768.))
            .mx_auto()
            .border_1()
            .border_color(self.palette().border)
            .rounded(px(theme_tokens::RADIUS_PANEL))
            .bg(self.palette().surface)
            .child(
                div()
                    .id(SharedString::from(format!("a11y-row-{seq}-title")))
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(title.clone())
                    .font_family("Geist")
                    .font_weight(FontWeight::MEDIUM)
                    .child(title)
                    .test_support(),
            )
            .child(if subtitle.trim().is_empty() {
                // An empty description is not announced: no role, so no empty node.
                div().into_any_element()
            } else {
                div()
                    .id(SharedString::from(format!("a11y-row-{seq}-description")))
                    .role(Role::Label)
                    .aria_label(subtitle.clone())
                    .aria_value(subtitle.clone())
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child(subtitle)
                    .test_support()
                    .into_any_element()
            })
    }

    pub(crate) fn page(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .max_w(px(768.))
            .mx_auto()
            .px_8()
            .py_6()
            .pb(px(48.))
    }

    fn choose_identity_file(
        &mut self,
        key: &'static str,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        let form_id = self.form.as_ref().map(|form| form.submission_id.clone());
        if save {
            let picker = crate::host::platform::choose_save_path(
                cx,
                &std::env::temp_dir(),
                "vibeface-recovery.json",
            );
            cx.spawn_in(window, async move |this, cx| match picker.await {
                Ok(Some(path)) => {
                    let _ = cx.update(|window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            if this.same_view_scope(generation, &network)
                                && this.form.as_ref().map(|form| &form.submission_id)
                                    == form_id.as_ref()
                            {
                                this.set_form_path(key, path, window, cx);
                            }
                        });
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.notice = Some(format!("保存位置选择失败：{error}"));
                        cx.notify();
                    });
                }
            })
            .detach();
        } else {
            let picker = crate::host::platform::choose_files(cx, false);
            cx.spawn_in(window, async move |this, cx| match picker.await {
                Ok(Some(paths)) => {
                    if let Some(path) = paths.into_iter().next() {
                        let _ = cx.update(|window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                if this.same_view_scope(generation, &network)
                                    && this.form.as_ref().map(|form| &form.submission_id)
                                        == form_id.as_ref()
                                {
                                    this.set_form_path(key, path, window, cx);
                                }
                            });
                        });
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.notice = Some(format!("恢复文件选择失败：{error}"));
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }
    fn set_form_path(
        &mut self,
        key: &str,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(field) = self
            .form
            .as_ref()
            .and_then(|form| form.fields.iter().find(|field| field.key == key))
        {
            field
                .control
                .set_value(path.display().to_string(), window, cx);
        }
        cx.notify();
    }
    fn choose_form_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        let form_id = self.form.as_ref().map(|form| form.submission_id.clone());
        let picker = crate::host::platform::choose_files(cx, false);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Some(paths)) = picker.await
                && let Some(path) = paths.first()
            {
                let path = path.display().to_string();
                let _ = cx.update(|window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        if this.same_view_scope(generation, &network)
                            && this.form.as_ref().map(|form| &form.submission_id)
                                == form_id.as_ref()
                            && let Some(form) = &this.form
                            && let Some(field) = form.fields.iter().find(|f| f.key == "file")
                        {
                            field.control.set_value(path, window, cx);
                        }
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }
}
impl Render for Desktop {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.a11y_row_seq.set(0);
        if matches!(self.route, Route::Chat(_)) {
            self.ensure_presence_timer(cx);
        }
        let p = self.palette();
        if let Some(fixture) = &self.fixture {
            return div()
                .size_full()
                .bg(p.background)
                .text_color(p.foreground)
                .p_8()
                .flex()
                .flex_col()
                .gap_4()
                .child("Vibeface 原生输入验收夹具")
                .child(Input::new(&fixture.input).aria_label("原生输入验收"))
                .child(
                    Button::new("fixture-submit")
                        .label("提交验收输入")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(fixture) = &mut this.fixture {
                                fixture.submit(cx);
                                cx.notify();
                            }
                        })),
                )
                .child(format!("已执行 {} 次输入动作", fixture.actions))
                .into_any_element();
        }
        let p = self.palette();
        let content = if let Some(form) = &self.form
            && matches!(form.editor, Editor::OpencodeEndpoint)
        {
            self.render_opencode_endpoint_form(form, cx)
        } else if let Some(form) = &self.form {
            self.page()
                .child(form.render())
                .children(
                    if self
                        .form
                        .as_ref()
                        .is_some_and(|form| form.fields.iter().any(|field| field.key == "file"))
                    {
                        Some(Button::new("choose-form-file").label("选择文件").on_click(
                            cx.listener(|this, _, window, cx| this.choose_form_file(window, cx)),
                        ))
                    } else {
                        None
                    },
                )
                .children(
                    if self
                        .form
                        .as_ref()
                        .is_some_and(|form| form.fields.iter().any(|field| field.key == "old_file"))
                    {
                        Some(
                            Button::new("choose-recovery-file")
                                .label("选择原恢复文件")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose_identity_file("old_file", false, window, cx)
                                })),
                        )
                    } else {
                        None
                    },
                )
                .children(
                    if self
                        .form
                        .as_ref()
                        .is_some_and(|form| form.fields.iter().any(|field| field.key == "new_file"))
                    {
                        Some(
                            Button::new("choose-recovery-destination")
                                .label("选择新恢复文件保存位置")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose_identity_file("new_file", true, window, cx)
                                })),
                        )
                    } else {
                        None
                    },
                )
                .children(
                    if self
                        .form
                        .as_ref()
                        .is_some_and(|form| matches!(form.editor, Editor::ChannelPost(_)))
                    {
                        Some(
                            Button::new("channel-attach")
                                .label("添加频道消息附件")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_attachment(window, cx)
                                })),
                        )
                    } else {
                        None
                    },
                )
                .children(self.attachments.iter().map(|file| {
                    div()
                        .child(format!("{} · {} 字节", file.name, file.size))
                        .child(self.button(
                            SharedString::from(format!("release-form-file-{}", file.hash)),
                            "释放选择",
                            Command::ReleaseAttachment {
                                conversation_id: self.attachment_scope.clone().unwrap_or_default(),
                                hash: file.hash.clone(),
                            },
                            cx,
                        ))
                }))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("save-form")
                                .disabled(
                                    self.form_pending
                                        || self.form.as_ref().is_some_and(|form| {
                                            form.editor.needs_node_operator()
                                                && !if form.owner_node_id.is_some() {
                                                    self.snapshot.can_configure_owner
                                                } else {
                                                    self.snapshot.can_configure
                                                }
                                        }),
                                )
                                .label(
                                    if self.form.as_ref().is_some_and(|form| {
                                        matches!(
                                            form.editor,
                                            Editor::EditBot
                                                | Editor::BotModel(_)
                                                | Editor::Schedule
                                                | Editor::EditSchedule(_)
                                        )
                                    }) {
                                        "发送修改请求"
                                    } else if self.form.as_ref().is_some_and(|form| {
                                        matches!(form.editor, Editor::CloseSettings(_))
                                    }) {
                                        "关闭未知提醒并取消待发依赖，原结果仍未知"
                                    } else {
                                        "确认并保存"
                                    },
                                )
                                .primary()
                                .small()
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.submit_form(window, cx)),
                                ),
                        )
                        .child(
                            Button::new("cancel-form")
                                .label("取消")
                                .secondary()
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.form = None;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element()
        } else {
            match &self.route {
                Route::Home => self.home(cx),
                Route::Chat(_) => self.chat(cx),
                Route::History(section) => self.conversation_history(*section, cx),
                Route::Task(_) => self.task_detail(cx),
                Route::Work { .. } => self.work_detail(cx),
                Route::Channel(_) => self.channel_detail(cx),
                Route::Tasks => self.tasks(cx),
                Route::Channels => self.channels(cx),
                Route::Memory => self.memory(cx),
                Route::Schedules => self.schedules(cx),
                Route::Devices => self.devices(cx),
                Route::Bot => self.bot_settings(cx),
                Route::Settings => self.settings(cx),
                Route::Node => self.node(cx),
                Route::Transfers => self.transfers(cx),
                Route::Connect => self.connection(cx),
                Route::Join => self
                    .page()
                    .child(self.open_editor(
                        "create-network",
                        "在所选本机 Node 创建个人网络",
                        Editor::CreateNetwork,
                        BTreeMap::new(),
                        cx,
                    ))
                    .child(self.open_editor(
                        "join-editor",
                        "通过邀请加入",
                        Editor::Join,
                        BTreeMap::new(),
                        cx,
                    ))
                    .child(self.open_editor(
                        "recover-editor",
                        "使用恢复文件",
                        Editor::Recovery,
                        BTreeMap::new(),
                        cx,
                    ))
                    .child(self.button(
                        "recovery-approve",
                        "批准待处理恢复",
                        Command::Identity(IdentityAction::Recovery(true)),
                        cx,
                    ))
                    .child(self.button(
                        "recovery-veto",
                        "否决待处理恢复",
                        Command::Identity(IdentityAction::Recovery(false)),
                        cx,
                    ))
                    .into_any_element(),
                Route::Logs => self.logs(cx),
            }
        };
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .h(px(56.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_8()
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .id("a11y-page-title")
                            .role(Role::Heading)
                            .aria_level(1)
                            .aria_label(SharedString::from(self.route.title()))
                            .text_lg()
                            .font_family("Geist")
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.route.title())
                            .test_support(),
                    )
                    .child(self.button("refresh", "刷新", Command::Refresh, cx)),
            )
            .child(
                div()
                    .id("a11y-connection-status")
                    .role(Role::Status)
                    .aria_label(SharedString::from(self.snapshot.status.clone()))
                    .aria_value(SharedString::from(self.snapshot.status.clone()))
                    .px_8()
                    .py_3()
                    .max_w(px(768.))
                    .mx_auto()
                    .w_full()
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(self.snapshot.status.clone())
                    .test_support(),
            );
        if self.snapshot.cached {
            main=main.child(self.row("离线缓存",format!("本机缓存时间 {}，省略 {} 项历史。当前设备、进度与结果尚未重新确认，缓存不会授予实时写入权限。",self.snapshot.cached_at_ms.map(|at|at.to_string()).unwrap_or_else(||"未知".into()),self.snapshot.cache_omitted)));
        }
        if let Some(node) = &self.snapshot.operator_unknown {
            main = main.child(
                self.row(
                    format!(
                        "{}结果待核对",
                        self.snapshot
                            .operator_unknown_kind
                            .as_deref()
                            .unwrap_or("本机设置操作")
                    ),
                    format!(
                        "字段：{}。{}原请求不会自动重试。关键操作不能用普通设置确认关闭。",
                        self.snapshot.operator_fields.join("、"),
                        if self.snapshot.operator_secret_changes {
                            "包含密钥修改，读回不会提供这些值；关闭提醒仍保留服务器结果未知。"
                        } else {
                            "先读取当前配置核对。"
                        }
                    ),
                )
                .child(self.button(
                    "read-operator-current",
                    "读取当前配置",
                    Command::EditSettings(crate::views::backend::SettingsKind::Node),
                    cx,
                ))
                .child(self.ask(
                    "ack-operator-unknown",
                    "我已核对原状态，关闭提醒",
                    Command::AcknowledgeOperatorUnknown(node.clone()),
                    cx,
                )),
            );
        }
        if let Some(plan) = &self.snapshot.identity_plan {
            main = main.child(
                self.row(
                    "恢复文件已保存，等待你确认",
                    format!(
                        "{}\nSHA-256 {}\n个人网络 {} · {}",
                        plan.backup_path, plan.sha256, plan.network_id, plan.state
                    ),
                )
                .child(self.ask(
                    "confirm-backup",
                    "我已保存并核对恢复文件，提交原计划",
                    Command::ConfirmIdentityBackup(plan.sha256.clone()),
                    cx,
                ))
                .child(self.button(
                    "reconcile-identity",
                    "查询原计划状态",
                    Command::ReconcileIdentity,
                    cx,
                ))
                .child(self.button(
                    "discard-identity",
                    "放弃未提交计划，保留恢复文件",
                    Command::DiscardIdentity,
                    cx,
                )),
            );
        }
        if let Some(notice) = &self.notice {
            main = main.child(
                div()
                    .max_w(px(704.))
                    .mx_auto()
                    .w_full()
                    .px_0()
                    .py_3()
                    .rounded(px(theme_tokens::RADIUS_CONTROL))
                    .bg(if self.notice_is_error {
                        p.danger.opacity(0.08)
                    } else {
                        p.success.opacity(0.08)
                    })
                    .text_color(if self.notice_is_error {
                        p.danger
                    } else {
                        p.muted
                    })
                    .child(notice.clone()),
            );
        }
        if let Some(command) = &self.confirmation {
            if let Some(summary) = self.delivery_confirmation(command) {
                main =
                    main.child(
                        div()
                            .px_6()
                            .py_3()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .id("delivery-confirmation-details")
                                    .max_h(px(340.))
                                    .overflow_y_scroll()
                                    .child(summary),
                            )
                            .child(Button::new("cancel-danger").label("取消").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.confirmation = None;
                                    this.bulk_ignore_armed_at = None;
                                    cx.notify();
                                }),
                            ))
                            .child(self.button("confirm-danger", "确认执行", command.clone(), cx)),
                    );
            } else {
                let message = match command {
                    Command::IgnoreQuestions(questions) => {
                        let values = self.snapshot.questions.iter().filter(|question| questions.iter().any(|(_, id)| id == &question.question_id)).cloned().collect::<Vec<_>>();
                        let labels = crate::views::questions::bulk_ignore_labels(&values);
                        format!("{}。{}", labels.confirm, labels.consequence)
                    }
                    Command::RestoreProfile { .. } => "按已读取的原始变更恢复此字段，其他配置保留。名称、模型等通过原Bot提交修改请求，执行结果仍需核对。".into(),
                    Command::SwitchProfile(_) => "切换会关闭当前连接。原身份、待发操作和恢复计划保留；未知写入需回原档案核对。".into(),
                    Command::StopWork { .. } => "停止请求会转发到执行设备，结果以设备确认的状态为准。".into(),
                    Command::ResolveWork { .. } => "仅记录你已经核实的结果，不重新执行工作。".into(),
                    Command::ConfirmIdentityBackup(_) => "请确认新恢复文件已保存，并核对显示的路径与摘要。".into(),
                    Command::DeliveryConfirm(_) => "按已显示的文件、费用与截止时间确认。结果未知时先查询原订单。".into(),
                    Command::AiSimplify => "保留主力 AI，关闭其余执行与备用？".into(),
                    _ => "请确认此操作。删除或撤销可能无法恢复。".into(),
                };
                main =
                    main.child(
                        div()
                            .px_6()
                            .py_3()
                            .flex()
                            .gap_3()
                            .child(message)
                            .child(Button::new("cancel-danger").label("取消").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.confirmation = None;
                                    this.bulk_ignore_armed_at = None;
                                    cx.notify();
                                }),
                            ))
                            .child(self.button("confirm-danger", "确认执行", command.clone(), cx)),
                    );
            }
        }
        if matches!(self.route, Route::Chat(_) | Route::History(_)) {
            // These pages manage their own scrolling; bound them to the space left under the title
            // and status rows so the composer is never pushed below the window.
            main = main.child(div().flex().flex_col().flex_1().min_h_0().child(content));
        } else {
            main = main.child(
                div()
                    .id("page-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content)
                    .children(
                        self.detail
                            .iter()
                            .map(|(name, value)| self.row(name.clone(), value.clone())),
                    ),
            );
        }
        div()
            .size_full()
            .flex()
            .bg(p.background)
            .text_color(p.foreground)
            .text_base()
            .child(self.shell_sidebar(cx))
            .child(main)
            .into_any_element()
    }
}

const MAX_NOTIFICATION_SEEN: usize = 512;

#[derive(Default)]
struct NotificationSeen {
    ids: std::collections::HashSet<String>,
    order: std::collections::VecDeque<String>,
}

impl NotificationSeen {
    fn clear(&mut self) {
        self.ids.clear();
        self.order.clear();
    }

    fn record(&mut self, id: &str) -> bool {
        if !self.ids.insert(id.to_owned()) {
            return false;
        }
        self.order.push_back(id.to_owned());
        while self.ids.len() > MAX_NOTIFICATION_SEEN {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.ids.remove(&oldest);
        }
        true
    }

    fn prune_against(&mut self, notifications: &[Notification]) {
        let active: std::collections::HashSet<&str> = notifications
            .iter()
            .map(|note| note.notification_id.as_str())
            .collect();
        self.ids.retain(|id| active.contains(id.as_str()));
        self.order.retain(|id| self.ids.contains(id));
    }
}

#[cfg(test)]
mod notification_seen_tests {
    use super::{MAX_NOTIFICATION_SEEN, Notification, NotificationSeen};

    fn note(id: &str) -> Notification {
        Notification {
            notification_id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn notification_seen_prunes_dismissed_and_caps_growth() {
        let mut seen = NotificationSeen::default();
        assert!(seen.record("n1"));
        assert!(!seen.record("n1"));
        assert!(seen.record("n2"));

        seen.prune_against(&[note("n2")]);
        assert_eq!(seen.ids.len(), 1);
        assert!(seen.ids.contains("n2"));
        assert!(!seen.ids.contains("n1"));

        for i in 0..(MAX_NOTIFICATION_SEEN + 100) {
            seen.record(&format!("bulk-{i}"));
        }
        assert_eq!(seen.ids.len(), MAX_NOTIFICATION_SEEN);
        assert_eq!(seen.order.len(), MAX_NOTIFICATION_SEEN);
        assert!(!seen.ids.contains("bulk-0"));
        assert!(
            seen.ids
                .contains(&format!("bulk-{}", MAX_NOTIFICATION_SEEN + 99))
        );
    }
}

#[cfg(all(test, feature = "native-ui-tests"))]
mod workflow_tests;
