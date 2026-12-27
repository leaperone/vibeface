//! Slim 3-view Vibeface Desktop shell (Tickets Studio, Local-History Assistant Chat, Devices).
use crate::{
    host,
    theme::{self, Palette},
    ui::{DesktopState, Route},
    views::{
        assistant,
        backend::{Command, Event},
        devices, tickets,
    },
};
use gpui_kit::*;
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

pub struct Desktop {
    pub tx: mpsc::UnboundedSender<Command>,
    events: mpsc::UnboundedReceiver<Event>,
    snapshots: watch::Receiver<Arc<DesktopState>>,
    state: Arc<DesktopState>,
    route: Route,
    dark: bool,
    pub notice: Option<String>,
    pub notice_is_error: bool,
    pub notifications: Rc<RefCell<host::platform::Notifications>>,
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
            events,
            snapshots,
            state,
            route: Route::Tickets,
            dark,
            notice: None,
            notice_is_error: false,
            notifications: Rc::new(RefCell::new(host::platform::Notifications::default())),
        }
    }

    fn drain_backend(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                Event::Notice { text, error } => {
                    self.notice = Some(text);
                    self.notice_is_error = error;
                    changed = true;
                }
                Event::StateUpdated => changed = true,
            }
        }
        if self.snapshots.has_changed().unwrap_or(false) {
            self.state = self.snapshots.borrow_and_update().clone();
            changed = true;
        }
        if changed {
            cx.notify();
        }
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
            "tickets": self.state.tickets.len(),
            "nodes": self.state.nodes.len(),
        })
    }

    pub fn open_notification_route(&mut self, _route: &str, cx: &mut Context<Self>) {
        self.route = Route::Tickets;
        cx.notify();
    }

    pub fn accept_join_activation(
        &mut self,
        ticket: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.notice = Some(format!(
            "Join invite received ({})",
            &ticket[..ticket.len().min(12)]
        ));
        self.notice_is_error = false;
        self.route = Route::Devices;
        cx.notify();
        true
    }
}

impl Render for Desktop {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = if self.dark {
            Palette::dark()
        } else {
            Palette::light()
        };

        let nav_items: [(&str, Route); 3] = [
            ("Tickets", Route::Tickets),
            ("Assistant", Route::Assistant),
            ("Devices", Route::Devices),
        ];
        let mut sidebar = div()
            .flex()
            .flex_col()
            .w(px(200.))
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
                        .text_color(palette.text_muted)
                        .child(self.state.status_label.clone()),
                ),
        );

        for (label, target) in nav_items {
            let active = matches!(
                (&self.route, &target),
                (Route::Tickets | Route::TicketDetail(_), Route::Tickets)
                    | (Route::Assistant, Route::Assistant)
                    | (Route::Devices | Route::Node, Route::Devices)
            );
            let target_click = target.clone();
            sidebar = sidebar.child(
                div()
                    .id(SharedString::from(format!("nav-{label}")))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if active {
                        palette.selected
                    } else {
                        palette.sidebar
                    })
                    .text_sm()
                    .text_color(if active {
                        palette.foreground
                    } else {
                        palette.muted
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate(target_click.clone(), cx);
                    }))
                    .child(label),
            );
        }

        let content: AnyElement = match self.route {
            Route::Tickets | Route::TicketDetail(_) => {
                tickets::render(&self.state, palette, self.tx.clone()).into_any_element()
            }
            Route::Assistant => {
                assistant::render(&self.state, palette, self.tx.clone()).into_any_element()
            }
            Route::Devices | Route::Node => {
                devices::render(&self.state, palette, self.tx.clone()).into_any_element()
            }
        };

        let mut right = div().flex().flex_col().flex_1().h_full();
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
                    .text_xs()
                    .text_color(if self.notice_is_error {
                        palette.danger
                    } else {
                        palette.muted
                    })
                    .child(note),
            );
        }
        right = right.child(div().flex_1().overflow_hidden().child(content));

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
