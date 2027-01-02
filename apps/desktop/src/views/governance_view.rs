//! Member list on the devices page, the recovery reminder, and 安全 in settings.
use crate::{
    app::Desktop,
    host::platform,
    theme::Palette,
    ui::Route,
    views::{backend::Command, governance::*},
};
use gpui_kit::{
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use std::path::PathBuf;
use vibeface_secure::membership::PendingRecovery;
use zeroize::Zeroizing;

/// What the person is confirming or filling in; cleared when the network changes.
pub(crate) struct GovernanceUi {
    pub busy: bool,
    removing: Option<String>,
    deciding: Option<(String, bool)>,
    reopened: Option<String>,
    rotating: bool,
    tried: bool,
    file: Option<PathBuf>,
    pub error: Option<String>,
    clear_inputs: bool,
    pub old: Entity<InputState>,
    pub new: Entity<InputState>,
    pub again: Entity<InputState>,
    _events: Vec<Subscription>,
}

impl GovernanceUi {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let [old, new, again] =
            [(); 3].map(|_| cx.new(|cx| InputState::new(window, cx).masked(true)));
        let events = [&old, &new, &again]
            .map(|input| {
                cx.subscribe(input, |this, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.governance.error = None;
                        cx.notify();
                    }
                })
            })
            .into();
        Self {
            busy: false,
            removing: None,
            deciding: None,
            reopened: None,
            rotating: false,
            tried: false,
            file: None,
            error: None,
            clear_inputs: false,
            old,
            new,
            again,
            _events: events,
        }
    }

    pub fn reset(&mut self) {
        self.busy = false;
        self.removing = None;
        self.deciding = None;
        self.reopened = None;
        self.close_form();
    }

    fn close_form(&mut self) {
        self.rotating = false;
        self.tried = false;
        self.file = None;
        self.error = None;
        self.clear_inputs = true;
    }

    pub fn done(&mut self, text: Option<String>, error: bool) {
        self.busy = false;
        if error {
            self.error = text;
        } else if text.is_some() {
            self.removing = None;
            self.deciding = None;
            self.close_form();
        }
    }

    pub fn flush(&mut self, window: &mut Window, cx: &mut App) {
        if std::mem::take(&mut self.clear_inputs) {
            for input in [&self.old, &self.new, &self.again] {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
    }
}

fn card(palette: Palette, border: Hsla) -> Div {
    div()
        .p_3()
        .rounded_md()
        .bg(palette.surface)
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap_2()
}

fn row() -> Div {
    div()
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .gap_2()
}

fn actions() -> Div {
    div().flex().flex_row().flex_wrap().gap_2()
}

fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

fn note(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_xs().text_color(color).child(text.into())
}

fn secret(input: &Entity<InputState>, cx: &App) -> Zeroizing<String> {
    Zeroizing::new(input.read(cx).value().to_string())
}

impl Desktop {
    fn govern(&mut self, command: GovernanceCommand, cx: &mut Context<Self>) {
        if self.governance.busy {
            return;
        }
        self.governance.busy = true;
        self.governance.error = None;
        let network_generation = self.state.network_generation;
        self.send(
            Command::Govern {
                network_generation,
                command,
            },
            cx,
        );
        cx.notify();
    }

    fn governance_button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(id.into())
            .label(label)
            .small()
            .w_auto()
            .disabled(self.governance.busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                act(this, cx);
                cx.notify();
            }))
    }

    fn governance_error(&self, palette: Palette) -> Option<Div> {
        self.governance
            .error
            .clone()
            .map(|error| note(error, palette.danger))
    }

    pub(crate) fn render_members(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = self.state.governance.as_ref()?;
        let mut list = card(palette, palette.border).child(title(MEMBERS));
        for (index, member) in view.members.iter().enumerate() {
            let id = member.device_id.clone();
            let name = member_name(member, index);
            let confirming = self.governance.removing.as_ref() == Some(&id);
            let text = div().flex().flex_col().flex_1().min_w_0().gap_1();
            let text = if confirming {
                text.child(title(format!("移除「{name}」？")).text_color(palette.danger))
                    .child(note(REMOVE_NOTICE, palette.muted))
            } else {
                text.child(div().text_sm().child(name.clone()))
                    .child(note(view.tags(member), palette.text_muted))
            };
            let mut buttons = actions();
            if confirming {
                buttons = buttons
                    .child(
                        self.governance_button(
                            format!("remove-confirm-{id}"),
                            REMOVE,
                            cx,
                            move |this, cx| {
                                this.govern(
                                    GovernanceCommand::Remove {
                                        device_id: id.clone(),
                                        name: name.clone(),
                                    },
                                    cx,
                                )
                            },
                        )
                        .danger(),
                    )
                    // 取消 takes the place of the first press, so a double click cannot confirm.
                    .child(
                        self.governance_button(
                            format!("remove-cancel-{}", member.device_id),
                            "取消",
                            cx,
                            |this, _| {
                                this.governance.removing = None;
                                this.governance.error = None;
                            },
                        )
                        .ghost(),
                    );
            } else if view.removable(&id) {
                buttons = buttons.child(
                    self.governance_button(format!("remove-{id}"), REMOVE, cx, move |this, _| {
                        this.governance.removing = Some(id.clone());
                        this.governance.error = None;
                    })
                    .accessibility_label(format!("移除「{name}」"))
                    .ghost(),
                );
            }
            list = list.child(row().child(text).child(buttons));
        }
        if self.governance.removing.is_some() {
            list = list.children(self.governance_error(palette));
        }
        Some(list.into_any_element())
    }

    /// Atop every other page while a recovery waits.
    pub(crate) fn render_recovery_alert(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = self.state.governance.as_ref()?;
        view.reminder()?;
        if self.route == Route::Node {
            return None;
        }
        Some(
            row()
                .px_4()
                .py_2()
                .bg(palette.surface)
                .border_b_1()
                .border_color(palette.danger)
                .child(title(PENDING))
                .child(
                    actions()
                        .items_center()
                        .child(note(
                            effective_in(view.effective_at_ms, now_ms()),
                            palette.danger,
                        ))
                        .child(
                            Button::new("recovery-alert")
                                .label(REOPEN)
                                .small()
                                .danger()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.navigate(Route::Node, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_pending(
        &self,
        view: &Governance,
        pending: &PendingRecovery,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let checkpoint = pending.checkpoint.clone();
        let changes = view.changes(pending);
        let deciding = self
            .governance
            .deciding
            .as_ref()
            .filter(|(shown, _)| *shown == checkpoint)
            .map(|(_, approve)| *approve);
        let mut body = card(palette, palette.danger).child(row().child(title(PENDING)).child(
            note(effective_in(view.effective_at_ms, now_ms()), palette.danger),
        ));
        body = match deciding {
            Some(approve) => body.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(title(if approve { CONFIRM_ASK } else { STOP_ASK }))
                    .child(note(
                        if approve { CONFIRM_NOTE } else { STOP_NOTE },
                        palette.muted,
                    )),
            ),
            None if changes.iter().any(|(_, added)| !added) => {
                body.child(note(OUT_IF_NOT_STOPPED, palette.muted))
            }
            None => body,
        };
        for (index, (member, added)) in changes.into_iter().enumerate() {
            let name = div().text_sm().child(member_name(member, index));
            let line = actions().items_center();
            body = body.child(if added {
                line.child(note("＋", palette.warning))
                    .child(name)
                    .child(note(ADDED, palette.warning))
            } else {
                line.child(note("－", palette.danger))
                    .child(name.text_color(palette.muted).line_through())
                    .when(member.device_id == view.me, |line| {
                        line.child(note(SELF_NAME, palette.text_muted))
                    })
            });
        }
        body = body.children(self.governance_error(palette));
        let ask = |approve: bool| {
            let checkpoint = checkpoint.clone();
            move |this: &mut Self, _: &mut Context<Self>| {
                this.governance.deciding = Some((checkpoint.clone(), approve));
                this.governance.error = None;
            }
        };
        let buttons = if let Some(approve) = deciding {
            let target = checkpoint.clone();
            let confirm = self.governance_button(
                "recovery-confirm",
                if approve { CONFIRM } else { STOP },
                cx,
                move |this, cx| {
                    this.govern(
                        GovernanceCommand::Decide {
                            checkpoint: target.clone(),
                            approve,
                        },
                        cx,
                    )
                },
            );
            let cancel = self
                .governance_button("recovery-cancel", "取消", cx, |this, _| {
                    this.governance.deciding = None;
                    this.governance.error = None;
                })
                .ghost();
            // 取消 takes the side of the first press, so a double click cannot confirm.
            if approve {
                actions().child(cancel).child(confirm.primary())
            } else {
                actions().child(confirm.danger()).child(cancel)
            }
        } else {
            let at = view.effective_at_ms;
            let hidden = checkpoint.clone();
            actions()
                .child(
                    self.governance_button("recovery-approve", CONFIRM, cx, ask(true))
                        .primary(),
                )
                .when(view.reminder().is_some(), |buttons| {
                    buttons.child(
                        self.governance_button("recovery-hide", ITS_ME, cx, move |this, cx| {
                            this.notice = Some(hidden_done(at, now_ms()));
                            this.notice_is_error = false;
                            this.govern(GovernanceCommand::HideRecovery(hidden.clone()), cx);
                        })
                        .ghost(),
                    )
                })
                .child(
                    self.governance_button("recovery-stop", STOP, cx, ask(false))
                        .danger(),
                )
        };
        body.child(buttons)
    }

    pub(crate) fn render_security(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(view) = self.state.governance.as_ref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let shown = view.reminder().or(view
            .pending
            .as_ref()
            .filter(|pending| self.governance.reopened.as_ref() == Some(&pending.checkpoint)));
        if let Some(pending) = shown {
            out.push(
                self.render_pending(view, pending, palette, cx)
                    .into_any_element(),
            );
        }
        if view.rotate_hint() {
            out.push(
                card(palette, palette.warning)
                    .child(title(LEAKED))
                    .child(note(LEAKED_NOTE, palette.muted))
                    .child(
                        actions()
                            .child(
                                self.governance_button("rotate-later", LATER, cx, |this, cx| {
                                    this.govern(GovernanceCommand::DismissRotateHint, cx)
                                })
                                .ghost(),
                            )
                            .child(
                                self.governance_button("rotate-now", ROTATE, cx, |this, _| {
                                    this.governance.rotating = true
                                })
                                .primary(),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let mut group = card(palette, palette.border).child(title(SECURITY));
        let status = match &view.pending {
            Some(pending) => {
                let checkpoint = pending.checkpoint.clone();
                actions()
                    .items_center()
                    .child(note(
                        effective_in(view.effective_at_ms, now_ms()),
                        palette.danger,
                    ))
                    .when(shown.is_none(), |status| {
                        status.child(self.governance_button(
                            "recovery-reopen",
                            REOPEN,
                            cx,
                            move |this, _| this.governance.reopened = Some(checkpoint.clone()),
                        ))
                    })
            }
            None => actions().child(note(NO_RECOVERY, palette.muted)),
        };
        group = group
            .child(row().child(div().text_sm().child(RECOVERY)).child(status))
            .child(row().child(div().text_sm().child(FILE)).child(note(
                format!("识别码 {}", recovery_code(&view.recovery_key)),
                palette.muted,
            )));
        if let Some(link) = view.recovery_link.clone() {
            group = group.child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(BY_PHONE))
                            .child(note(BY_PHONE_HINT, palette.muted)),
                    )
                    .child(self.governance_button(
                        "copy-recovery-link",
                        COPY_LINK,
                        cx,
                        move |this, cx| {
                            platform::copy_text(cx, link.clone());
                            this.notice = Some("已复制找回链接到剪贴板。".into());
                            this.notice_is_error = false;
                        },
                    )),
            );
        }
        let open = self.governance.rotating || view.unfinished;
        group = group.child(
            row().child(div().text_sm().child(PASSWORD)).child(
                actions()
                    .items_center()
                    .children(
                        view.recovery_since_ms
                            .map(|at| note(changed_on(at), palette.muted)),
                    )
                    .when(!open, |status| {
                        status.child(self.governance_button(
                            "rotate-open",
                            ROTATE,
                            cx,
                            |this, _| this.governance.rotating = true,
                        ))
                    }),
            ),
        );
        if open {
            group = group.child(if view.unfinished {
                self.render_unfinished(palette, cx)
            } else {
                self.render_rotation(palette, cx)
            });
        } else if shown.is_none() {
            group = group.children(self.governance_error(palette));
        }
        out.push(group.into_any_element());
        out
    }

    fn secret_field(
        &self,
        label: &'static str,
        input: &Entity<InputState>,
        palette: Palette,
    ) -> AnyElement {
        self.labeled_field(
            label,
            Input::new(input)
                .aria_label(label)
                .disabled(self.governance.busy)
                .into_any_element(),
            palette,
        )
    }

    fn render_unfinished(&self, palette: Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(note(
                "上次换密码还没确认结果。输入当时设置的新密码继续，不会重复更换。",
                palette.muted,
            ))
            .child(self.secret_field(NEW_PASSWORD, &self.governance.new, palette))
            .children(self.governance_error(palette))
            .child(
                actions().child(
                    self.governance_button("rotate-finish", "继续", cx, |this, cx| {
                        let password = secret(&this.governance.new, cx);
                        if password.is_empty() {
                            this.governance.error = Some("还没输入新密码。".into());
                        } else {
                            this.govern(GovernanceCommand::FinishRotation(password), cx);
                        }
                    })
                    .primary(),
                ),
            )
    }

    fn render_rotation(&self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let ui = &self.governance;
        let chosen = ui
            .file
            .as_ref()
            .and_then(|file| file.file_name())
            .map_or_else(
                || "未选择".into(),
                |name| name.to_string_lossy().into_owned(),
            );
        let password = secret(&ui.new, cx);
        let strength = password_strength(&password);
        let strength_line = match strength {
            Strength::Short if !ui.tried => note(SHORT, palette.text_muted),
            Strength::Strong => note(strength.label(), palette.success),
            Strength::Fair => note(strength.label(), palette.muted),
            weak => note(weak.label(), palette.danger),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(note(REPLACE_HINT, palette.muted))
            .child(
                self.labeled_field(
                    FILE,
                    actions()
                        .items_center()
                        .child(self.governance_button(
                            "rotate-file",
                            "选择文件",
                            cx,
                            |this, cx| this.pick_recovery_file(cx),
                        ))
                        .child(note(chosen, palette.muted))
                        .into_any_element(),
                    palette,
                ),
            )
            .child(self.secret_field(OLD_PASSWORD, &ui.old, palette))
            .child(self.secret_field(NEW_PASSWORD, &ui.new, palette))
            .child(strength_line)
            .child(self.secret_field(AGAIN, &ui.again, palette))
            .children(self.governance_error(palette))
            .child(
                actions()
                    .child(
                        self.governance_button("rotate-cancel", "取消", cx, |this, _| {
                            this.governance.close_form()
                        })
                        .ghost(),
                    )
                    .child(
                        self.governance_button(
                            "rotate-submit",
                            if ui.busy {
                                "处理中"
                            } else {
                                "换密码并保存新文件"
                            },
                            cx,
                            |this, cx| this.submit_rotation(cx),
                        )
                        .primary(),
                    ),
            )
    }

    fn pick_recovery_file(&mut self, cx: &mut Context<Self>) {
        let generation = self.state.network_generation;
        let picker = platform::choose_files(cx, false);
        cx.spawn(async move |this, cx| {
            let picked = picker.await;
            let _ = this.update(cx, |this, cx| {
                if this.state.network_generation != generation {
                    if matches!(&picked, Ok(Some(paths)) if !paths.is_empty()) {
                        this.notice =
                            Some("个人网络已切换，所选恢复文件没有用上。请重新选择。".into());
                        this.notice_is_error = true;
                        cx.notify();
                    }
                    return;
                }
                match picked {
                    Ok(paths) => {
                        if let Some(path) = paths.and_then(|paths| paths.into_iter().next()) {
                            this.governance.file = Some(path);
                            this.governance.error = None;
                        }
                    }
                    Err(error) => this.governance.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_rotation(&mut self, cx: &mut Context<Self>) {
        let ui = &mut self.governance;
        ui.tried = true;
        let (old_password, new_password) = (secret(&ui.old, cx), secret(&ui.new, cx));
        let again = secret(&ui.again, cx);
        if let Err(error) = check_rotation(ui.file.as_ref(), &old_password, &new_password, &again) {
            ui.error = Some(error.into());
            return;
        }
        let Some(file) = ui.file.clone() else {
            return;
        };
        let generation = self.state.network_generation;
        let directory = file.parent().map(PathBuf::from).unwrap_or_default();
        let picker = platform::choose_save_path(cx, &directory, &recovery_file_name());
        cx.spawn(async move |this, cx| {
            let picked = picker.await;
            let _ = this.update(cx, |this, cx| {
                if this.state.network_generation != generation || !this.governance.rotating {
                    return;
                }
                match picked {
                    Ok(Some(new_file)) => this.govern(
                        GovernanceCommand::Rotate {
                            file,
                            old_password,
                            new_file,
                            new_password,
                        },
                        cx,
                    ),
                    Ok(None) => {}
                    Err(error) => this.governance.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
