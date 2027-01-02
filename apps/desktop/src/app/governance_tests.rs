use super::Desktop;
use crate::{
    ui::{DesktopState, JoinReview, Route},
    views::{
        backend::{Command, Event},
        governance::{Governance, GovernanceCommand, MANAGE, MISMATCH, Reminders},
    },
};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AnyWindowHandle, AppContext, Entity, SharedString, TestAppContext, WindowOptions};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, watch};
use vibeface_secure::membership::{IdentityKind, Member, PendingRecovery};

struct Harness {
    window: AnyWindowHandle,
    view: Entity<Desktop>,
    commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
    snapshots: watch::Sender<Arc<DesktopState>>,
}

fn member(id: &str, kind: IdentityKind, manage: bool) -> Member {
    Member {
        device_id: id.into(),
        kind,
        name: id.into(),
        manage,
    }
}

fn governance() -> Governance {
    let members = vec![
        member("me", IdentityKind::Client, true),
        member("entry", IdentityKind::Node, false),
        member("phone", IdentityKind::Client, true),
    ];
    Governance {
        me: "me".into(),
        entry: "entry".into(),
        recovery_key: "ab".repeat(32),
        pending: Some(PendingRecovery {
            checkpoint: "c1".into(),
            effective_at_ms: 0,
            members: vec![members[0].clone(), members[1].clone()],
        }),
        members,
        effective_at_ms: crate::views::governance::now_ms() + 7_200_000,
        ..Default::default()
    }
}

fn state(governance: Option<Governance>) -> Arc<DesktopState> {
    Arc::new(DesktopState {
        connected: true,
        network_generation: 3,
        pending_joins: vec![JoinReview {
            id: "j1".into(),
            name: "tablet".into(),
            is_node: false,
            pending: false,
            code: Some("123456".into()),
        }],
        governance,
        ..Default::default()
    })
}

impl Harness {
    fn open(cx: &mut TestAppContext, route: Route, governance: Option<Governance>) -> Self {
        cx.update(gpui_kit::init);
        let (tx, commands) = mpsc::unbounded_channel();
        let (events, event_rx) = mpsc::unbounded_channel();
        let (snapshots, snapshot_rx) = watch::channel(state(governance));
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| Desktop::new(tx, event_rx, snapshot_rx, window, cx))
            })
            .unwrap()
        });
        cx.simulate_window_resize(
            window,
            gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(1600.)),
        );
        view.update(cx, |view, cx| view.navigate(route, cx));
        let mut harness = Self {
            window,
            view,
            commands,
            events,
            snapshots,
        };
        assert!(harness.sent().is_empty());
        harness
    }

    fn click(&self, cx: &mut TestAppContext, id: &str) {
        let id = SharedString::from(id.to_owned());
        self.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn label(&self, cx: &mut TestAppContext, id: &str) -> Option<String> {
        let id = SharedString::from(id.to_owned());
        self.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window
                    .try_find(id)
                    .map(|found| found.label().unwrap_or_default().to_owned())
            })
            .unwrap()
    }

    fn has(&self, cx: &mut TestAppContext, id: &str) -> bool {
        self.label(cx, id).is_some()
    }

    fn sent(&mut self) -> Vec<GovernanceCommand> {
        let mut sent = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            if let Command::Govern {
                network_generation,
                command,
            } = command
            {
                assert_eq!(network_generation, 3);
                sent.push(command);
            }
        }
        sent
    }

    fn settle(&self, cx: &mut TestAppContext, next: Governance, text: Option<&str>, error: bool) {
        self.snapshots.send(state(Some(next))).unwrap();
        self.events
            .send(Event::GovernanceDone {
                generation: 3,
                text: text.map(str::to_owned),
                error,
            })
            .unwrap();
        self.view.update(cx, |view, cx| view.drain_backend(cx));
        cx.run_until_parked();
    }

    fn fill(&self, cx: &mut TestAppContext, values: [&str; 3]) {
        self.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                self.view.update(cx, |view, cx| {
                    let ui = &view.governance;
                    for (input, value) in [ui.old.clone(), ui.new.clone(), ui.again.clone()]
                        .into_iter()
                        .zip(values)
                    {
                        input.update(cx, |input, cx| {
                            input.set_value(value.to_owned(), window, cx)
                        });
                    }
                });
            })
            .unwrap();
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn removing_a_device_waits_for_confirmation(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, Route::Devices, Some(governance()));
    assert_eq!(h.label(cx, "manage-j1").as_deref(), Some(MANAGE));
    assert!(!h.has(cx, "remove-me") && !h.has(cx, "remove-entry"));
    h.click(cx, "remove-phone");
    h.click(cx, "remove-cancel-phone");
    assert!(h.sent().is_empty());
    h.click(cx, "remove-phone");
    h.click(cx, "remove-confirm-phone");
    assert!(matches!(
        h.sent().as_slice(),
        [GovernanceCommand::Remove { device_id, .. }] if device_id == "phone"
    ));
    let mut after = governance();
    after.members.pop();
    h.settle(cx, after, Some("已移除「phone」"), false);
    assert!(!h.has(cx, "remove-phone") && !h.has(cx, "remove-confirm-phone"));
}

#[gpui_kit::test]
fn other_devices_get_no_governance_controls(cx: &mut TestAppContext) {
    let h = Harness::open(cx, Route::Devices, None);
    assert!(!h.has(cx, "remove-phone") && !h.has(cx, "recovery-alert"));
    h.view.update(cx, |view, cx| view.navigate(Route::Node, cx));
    assert!(!h.has(cx, "rotate-open"));
}

#[gpui_kit::test]
fn a_waiting_recovery_is_decided_from_settings(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, Route::Devices, Some(governance()));
    h.click(cx, "recovery-alert");
    h.view
        .read_with(cx, |view, _| assert_eq!(view.route, Route::Node));

    h.click(cx, "recovery-hide");
    assert!(matches!(h.sent().as_slice(), [GovernanceCommand::HideRecovery(c)] if c == "c1"));
    let mut hidden = governance();
    hidden.reminders.hidden = Some("c1".into());
    h.settle(cx, hidden, None, false);
    assert!(!h.has(cx, "recovery-stop"));
    h.click(cx, "recovery-reopen");
    assert!(!h.has(cx, "recovery-hide"));

    h.click(cx, "recovery-approve");
    h.click(cx, "recovery-cancel");
    assert!(h.sent().is_empty());
    h.click(cx, "recovery-stop");
    h.click(cx, "recovery-confirm");
    assert!(matches!(
        h.sent().as_slice(),
        [GovernanceCommand::Decide { checkpoint, approve: false }] if checkpoint == "c1"
    ));

    let mut stopped = governance();
    stopped.pending = None;
    stopped.reminders = Reminders {
        hidden: None,
        leaked_key: Some(stopped.recovery_key.clone()),
    };
    h.settle(cx, stopped, Some("已拦下"), false);
    assert!(!h.has(cx, "recovery-confirm"));
    h.click(cx, "rotate-now");
    assert!(h.has(cx, "rotate-submit"));
}

#[gpui_kit::test]
fn changing_the_password_checks_the_form_and_resumes(cx: &mut TestAppContext) {
    let mut idle = governance();
    idle.pending = None;
    let mut h = Harness::open(cx, Route::Node, Some(idle.clone()));
    h.click(cx, "rotate-open");
    h.click(cx, "rotate-file");
    let old = PathBuf::from("/keys/old.json");
    cx.simulate_path_prompt_response(|_| Some(vec![old.clone()]));
    cx.run_until_parked();

    h.fill(cx, ["old password", "kettle9fishes", "other"]);
    h.click(cx, "rotate-submit");
    assert!(h.sent().is_empty());
    h.view.read_with(cx, |view, _| {
        assert_eq!(view.governance.error.as_deref(), Some(MISMATCH))
    });

    h.fill(cx, ["old password", "kettle9fishes", "kettle9fishes"]);
    h.click(cx, "rotate-submit");
    let new = PathBuf::from("/keys/new.json");
    cx.simulate_new_path_selection(|dir| {
        assert_eq!(dir, std::path::Path::new("/keys"));
        Some(new.clone())
    });
    cx.run_until_parked();
    assert!(matches!(
        h.sent().as_slice(),
        [GovernanceCommand::Rotate { file, old_password, new_file, new_password }]
            if *file == old && *new_file == new
                && old_password.as_str() == "old password"
                && new_password.as_str() == "kettle9fishes"
    ));

    let mut unfinished = idle.clone();
    unfinished.unfinished = true;
    h.settle(cx, unfinished, Some("未确认"), true);
    h.click(cx, "rotate-finish");
    assert!(matches!(
        h.sent().as_slice(),
        [GovernanceCommand::FinishRotation(password)] if password.as_str() == "kettle9fishes"
    ));
    h.settle(cx, idle, Some("已换密码"), false);
    assert!(h.has(cx, "rotate-open"));
    h.view.read_with(cx, |view, cx| {
        assert!(view.governance.new.read(cx).value().is_empty());
    });
}

#[gpui_kit::test]
fn settings_copy_the_recovery_link_for_a_phone(cx: &mut TestAppContext) {
    let mut view = governance();
    view.pending = None;
    view.recovery_link = Some("vibeface://join?recover=entry".into());
    let h = Harness::open(cx, Route::Node, Some(view));
    h.click(cx, "copy-recovery-link");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("vibeface://join?recover=entry".into())
    );
}
