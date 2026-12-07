use crate::{
    app::Desktop,
    theme_tokens,
    ui::{Route, Task},
};
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use vibeface_protocol::workspace::{Assignment, TaskAction, TaskState, WorkspaceTask};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDagNode {
    pub task: WorkspaceTask,
    pub depth: usize,
    pub assignment: Option<Assignment>,
    pub dependency_titles: Vec<String>,
    pub children: Vec<TaskDagNode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDagSummary {
    pub roots: Vec<TaskDagNode>,
    pub flat: Vec<TaskDagNode>,
    pub total: usize,
    pub completed: usize,
    pub running: usize,
    pub waiting_dependencies: usize,
    pub waiting_user: usize,
    pub percent: usize,
}

pub fn provider_display_name(provider: Option<&str>) -> Option<&str> {
    let provider = provider.filter(|value| !value.is_empty())?;
    Some(match provider {
        "codex" => "Codex",
        "cursor" => "Cursor",
        "claude" => "Claude Code",
        "pi" => "pi",
        "opencode" => "opencode",
        "antigravity" => "Antigravity",
        other => other,
    })
}

pub fn task_state_label(state: TaskState) -> &'static str {
    match state {
        TaskState::NotStarted => "未开始",
        TaskState::Running => "执行中",
        TaskState::WaitingDependencies => "等待依赖",
        TaskState::WaitingUser => "等待你决定",
        TaskState::UpdatePending => "更新待承接",
        TaskState::StopPending => "停止待确认",
        TaskState::NeedsReconciliation => "结果待确认",
        TaskState::Completed => "已完成",
        TaskState::Cancelled => "已取消",
        TaskState::Deferred => "稍后处理",
    }
}

/// Project workspace tasks and assignments into an ordered hierarchy with dependency titles and progress counts.
pub fn build_task_dag(
    tasks: &[WorkspaceTask],
    assignments: &[Assignment],
    root_task_id: Option<&str>,
) -> TaskDagSummary {
    let scoped: Vec<&WorkspaceTask> = match root_task_id.filter(|id| !id.is_empty()) {
        Some(root_id) => tasks
            .iter()
            .filter(|task| task.root_task_id == root_id)
            .collect(),
        None => tasks.iter().collect(),
    };
    let all_by_id: HashMap<&str, &WorkspaceTask> = tasks
        .iter()
        .map(|task| (task.task_id.as_str(), task))
        .collect();
    let by_id: HashMap<&str, &WorkspaceTask> = scoped
        .iter()
        .map(|task| (task.task_id.as_str(), *task))
        .collect();
    let assignment_by_id: HashMap<&str, &Assignment> = assignments
        .iter()
        .map(|item| (item.assignment_id.as_str(), item))
        .collect();
    let mut children_by_parent: HashMap<&str, Vec<&WorkspaceTask>> = HashMap::new();
    let mut root_tasks: Vec<&WorkspaceTask> = Vec::new();

    let mut ordered = scoped.clone();
    ordered.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    for task in &ordered {
        if let Some(parent_id) = task
            .parent_task_id
            .as_deref()
            .filter(|id| !id.is_empty() && by_id.contains_key(*id))
        {
            children_by_parent.entry(parent_id).or_default().push(*task);
        } else {
            root_tasks.push(*task);
        }
    }

    let mut visited: HashSet<&str> = HashSet::new();
    let mut roots: Vec<TaskDagNode> = Vec::new();
    for task in &root_tasks {
        if !visited.contains(task.task_id.as_str()) {
            roots.push(build_node(
                task,
                0,
                &all_by_id,
                &assignment_by_id,
                &children_by_parent,
                &mut visited,
            ));
        }
    }
    for task in &ordered {
        if !visited.contains(task.task_id.as_str()) {
            roots.push(build_node(
                task,
                0,
                &all_by_id,
                &assignment_by_id,
                &children_by_parent,
                &mut visited,
            ));
        }
    }

    let mut flat = Vec::with_capacity(scoped.len());
    flatten_nodes(&roots, &mut flat);

    let total = scoped.len();
    let completed = scoped
        .iter()
        .filter(|task| task.state == TaskState::Completed)
        .count();
    let running = scoped
        .iter()
        .filter(|task| matches!(task.state, TaskState::Running | TaskState::UpdatePending))
        .count();
    let waiting_dependencies = scoped
        .iter()
        .filter(|task| task.state == TaskState::WaitingDependencies)
        .count();
    let waiting_user = scoped
        .iter()
        .filter(|task| {
            matches!(
                task.state,
                TaskState::WaitingUser | TaskState::NeedsReconciliation
            )
        })
        .count();
    let percent = if total > 0 {
        ((completed as f64 / total as f64) * 100.0).round() as usize
    } else {
        0
    };

    TaskDagSummary {
        roots,
        flat,
        total,
        completed,
        running,
        waiting_dependencies,
        waiting_user,
        percent,
    }
}

fn build_node<'a>(
    task: &'a WorkspaceTask,
    depth: usize,
    all_by_id: &HashMap<&str, &WorkspaceTask>,
    assignment_by_id: &HashMap<&str, &Assignment>,
    children_by_parent: &HashMap<&str, Vec<&'a WorkspaceTask>>,
    visited: &mut HashSet<&'a str>,
) -> TaskDagNode {
    visited.insert(task.task_id.as_str());
    let assignment = task
        .current_assignment
        .as_deref()
        .filter(|id| !id.is_empty())
        .and_then(|id| assignment_by_id.get(id))
        .copied()
        .cloned();
    let dependency_titles = task
        .dependencies
        .iter()
        .map(|id| {
            all_by_id
                .get(id.as_str())
                .map(|dep| dep.title.clone())
                .unwrap_or_else(|| id.clone())
        })
        .collect();
    let mut children = Vec::new();
    if let Some(child_tasks) = children_by_parent.get(task.task_id.as_str()) {
        for child in child_tasks {
            if !visited.contains(child.task_id.as_str()) {
                children.push(build_node(
                    child,
                    depth + 1,
                    all_by_id,
                    assignment_by_id,
                    children_by_parent,
                    visited,
                ));
            }
        }
    }
    TaskDagNode {
        task: task.clone(),
        depth,
        assignment,
        dependency_titles,
        children,
    }
}

fn flatten_nodes(nodes: &[TaskDagNode], out: &mut Vec<TaskDagNode>) {
    for node in nodes {
        out.push(node.clone());
        flatten_nodes(&node.children, out);
    }
}

/// Progress line for a task DAG, matching web and mobile.
pub fn task_dag_progress_summary(dag: &TaskDagSummary) -> String {
    let mut parts = vec![format!("已完成 {}/{}", dag.completed, dag.total)];
    if dag.running > 0 {
        parts.push(format!("执行中 {}", dag.running));
    }
    if dag.waiting_dependencies > 0 {
        parts.push(format!("等待依赖 {}", dag.waiting_dependencies));
    }
    if dag.waiting_user > 0 {
        parts.push(format!("待确认 {}", dag.waiting_user));
    }
    parts.join(" · ")
}

/// Owner, device and provider under a DAG node title.
pub fn task_dag_node_subtitle(
    bot_name: Option<&str>,
    device_name: Option<&str>,
    provider: Option<&str>,
) -> String {
    let mut parts = vec![bot_name.unwrap_or("所属 Bot 未加载")];
    if let Some(device) = device_name.filter(|name| !name.is_empty()) {
        parts.push(device);
    }
    if let Some(provider) = provider_display_name(provider) {
        parts.push(provider);
    }
    parts.join(" · ")
}

fn parse_task_state(state: &str) -> TaskState {
    match state {
        "not_started" => TaskState::NotStarted,
        "running" => TaskState::Running,
        "waiting_dependencies" => TaskState::WaitingDependencies,
        "waiting_user" => TaskState::WaitingUser,
        "update_pending" => TaskState::UpdatePending,
        "stop_pending" => TaskState::StopPending,
        "needs_reconciliation" => TaskState::NeedsReconciliation,
        "completed" => TaskState::Completed,
        "cancelled" => TaskState::Cancelled,
        "deferred" => TaskState::Deferred,
        _ => TaskState::NotStarted,
    }
}

/// Adapt the desktop snapshot's `ui::Task` view model to `WorkspaceTask`.
fn to_protocol_task(task: &Task) -> WorkspaceTask {
    WorkspaceTask {
        task_id: task.task_id.clone(),
        channel_id: task.channel_id.clone(),
        root_task_id: task.root_task_id.clone(),
        parent_task_id: task.parent_task_id.clone(),
        owner_bot: task.owner_bot.clone(),
        title: task.title.clone(),
        request: task.request.clone(),
        expected_result: task.expected_result.clone(),
        source_events: task.source_events.clone(),
        dependencies: task.dependencies.clone(),
        reply_only: false,
        revision: task.revision,
        action: TaskAction::Continue,
        request_event: String::new(),
        event_hash: String::new(),
        created_at_ms: task.created_at_ms,
        updated_at_ms: 0,
        state: parse_task_state(&task.state),
        waiting_reason: task.waiting_reason.clone(),
        current_assignment: task.current_assignment.clone(),
        provider: task.provider.clone(),
        model: None,
        cwd: None,
        gate_question_id: None,
    }
}

impl Desktop {
    pub(crate) fn task_dag_panel(
        &self,
        tasks: &[Task],
        root_task_id: Option<&str>,
        active_task_id: Option<&str>,
        title: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let protocol_tasks: Vec<WorkspaceTask> = tasks.iter().map(to_protocol_task).collect();
        let dag = build_task_dag(&protocol_tasks, &self.snapshot.assignments, root_task_id);
        if dag.total == 0 {
            return None;
        }

        let palette = self.palette();
        let tokens = if self.dark {
            &theme_tokens::DARK
        } else {
            &theme_tokens::LIGHT
        };
        let surface_muted: Hsla = rgba(tokens.surface_muted).into();
        let warning: Hsla = rgba(tokens.warning).into();
        let border_strong: Hsla = rgba(tokens.border_strong).into();

        let summary = task_dag_progress_summary(&dag);
        let fill_ratio = (dag.completed as f32 / dag.total as f32).clamp(0.0, 1.0);
        let mut progress_track = div()
            .w_full()
            .h(px(6.))
            .rounded(px(theme_tokens::RADIUS_PILL))
            .bg(surface_muted)
            .overflow_hidden();
        if dag.completed > 0 {
            progress_track = progress_track.child(
                div()
                    .h_full()
                    .w(relative(fill_ratio))
                    .rounded(px(theme_tokens::RADIUS_PILL))
                    .bg(palette.foreground),
            );
        }

        let header = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(theme_tokens::SPACE_2))
            .child(
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(theme_tokens::SPACE_2))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child(format!("{title} · {summary}")),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(palette.muted)
                            .child(format!("{}/{}", dag.completed, dag.total)),
                    ),
            )
            .child(progress_track);

        let mut list = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(theme_tokens::SPACE_2));

        for node in &dag.flat {
            let bot_name = self
                .snapshot
                .bots
                .iter()
                .find(|bot| bot.bot_id == node.task.owner_bot)
                .map(|bot| bot.name.as_str());
            let device_name = node.assignment.as_ref().and_then(|assignment| {
                self.snapshot
                    .nodes
                    .iter()
                    .find(|item| item.device_id == assignment.execution_node)
                    .map(|item| item.name.as_str())
            });
            let subtitle =
                task_dag_node_subtitle(bot_name, device_name, node.task.provider.as_deref());
            let active = active_task_id == Some(node.task.task_id.as_str());
            let indent = node.depth.min(3);

            let pill_color = match node.task.state {
                TaskState::Completed => palette.success,
                TaskState::Running => palette.accent,
                TaskState::NeedsReconciliation
                | TaskState::WaitingUser
                | TaskState::StopPending => warning,
                _ => palette.muted,
            };
            let state_pill = div()
                .flex_shrink_0()
                .px(px(theme_tokens::SPACE_2))
                .py(px(2.))
                .rounded(px(theme_tokens::RADIUS_PILL))
                .border_1()
                .border_color(pill_color)
                .bg(surface_muted)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(pill_color)
                .child(task_state_label(node.task.state));

            let task_id = node.task.task_id.clone();
            let generation = self.snapshot.generation;
            let network = self.snapshot.network.clone();

            let mut row = div()
                .id(SharedString::from(format!(
                    "task-dag-node-{}",
                    node.task.task_id
                )))
                .flex()
                .flex_col()
                .gap(px(theme_tokens::SPACE_1))
                .rounded(px(theme_tokens::RADIUS_CONTROL))
                .border_1()
                .px(px(theme_tokens::SPACE_3))
                .py(px(theme_tokens::SPACE_2))
                .text_sm()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.same_view_scope(generation, &network) {
                        this.navigate(Route::Task(task_id.clone()), cx);
                    }
                }));

            if indent > 0 {
                row = row.ml(px((indent * 14) as f32));
            }
            row = if active {
                row.border_color(border_strong).bg(palette.selected)
            } else {
                row.border_color(palette.border)
                    .bg(palette.surface)
                    .hover(move |style| style.bg(surface_muted))
            };

            row = row
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .gap(px(theme_tokens::SPACE_2))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.foreground)
                                .child(node.task.title.clone()),
                        )
                        .child(state_pill)
                        .child(div().flex_shrink_0().text_color(palette.muted).child("›")),
                )
                .child(div().text_xs().text_color(palette.muted).child(subtitle));

            if !node.dependency_titles.is_empty() {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child(format!("依赖：{}", node.dependency_titles.join("、"))),
                );
            }
            if let Some(reason) = node
                .task
                .waiting_reason
                .as_deref()
                .filter(|text| !text.is_empty())
            {
                row = row.child(div().text_xs().text_color(warning).child(reason.to_owned()));
            }

            list = list.child(row);
        }

        Some(
            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(theme_tokens::SPACE_3))
                .rounded(px(theme_tokens::RADIUS_PANEL))
                .border_1()
                .border_color(palette.border)
                .bg(palette.surface)
                .p(px(theme_tokens::SPACE_3))
                .child(header)
                .child(list)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        TaskDagSummary, build_task_dag, provider_display_name, task_dag_node_subtitle,
        task_dag_progress_summary, task_state_label,
    };
    use std::collections::BTreeMap;
    use vibeface_protocol::workspace::{
        Assignment, AssignmentState, TaskAction, TaskState, WorkspaceTask,
    };

    fn make_task(
        task_id: &str,
        root_task_id: &str,
        parent_task_id: Option<&str>,
        title: &str,
        created_at_ms: i64,
        state: TaskState,
    ) -> WorkspaceTask {
        WorkspaceTask {
            task_id: task_id.into(),
            channel_id: None,
            root_task_id: root_task_id.into(),
            parent_task_id: parent_task_id.map(str::to_owned),
            owner_bot: "bot-a".into(),
            title: title.into(),
            request: "req".into(),
            expected_result: "res".into(),
            source_events: vec![],
            dependencies: vec![],
            reply_only: false,
            revision: 1,
            action: TaskAction::Continue,
            request_event: "ev".into(),
            event_hash: "ev".into(),
            created_at_ms,
            updated_at_ms: created_at_ms,
            state,
            waiting_reason: None,
            current_assignment: None,
            provider: None,
            model: None,
            cwd: None,
            gate_question_id: None,
        }
    }

    fn make_assignment(assignment_id: &str, task_id: &str, execution_node: &str) -> Assignment {
        Assignment {
            submitted_result: None,
            trigger_message_id: None,
            source_event: None,
            assignment_id: assignment_id.into(),
            task_id: task_id.into(),
            started_revision: 1,
            bot_id: "backend".into(),
            execution_node: execution_node.into(),
            bot_owner_epoch: 1,
            channel_owner_epoch: None,
            work_id: None,
            basis: BTreeMap::new(),
            resource_roots: vec![],
            automatic: true,
            accepted_revision: None,
            adopted_revision: None,
            completed_revision: None,
            state: AssignmentState::Completed,
            result: None,
            event_hash: "ev1".into(),
            created_at_ms: 2,
        }
    }

    #[test]
    fn builds_hierarchy_depths_ordering_assignments_and_dependency_titles() {
        let mut root = make_task(
            "root",
            "root",
            None,
            "总目标",
            1,
            TaskState::WaitingDependencies,
        );
        root.dependencies = vec!["c2".into(), "outside".into(), "missing-id".into()];
        root.waiting_reason = Some("等前置任务完成".into());

        let mut c2 = make_task(
            "c2",
            "root",
            Some("root"),
            "前端页面",
            3,
            TaskState::Running,
        );
        c2.dependencies = vec!["c1".into()];
        c2.provider = Some("antigravity".into());

        let mut c1 = make_task(
            "c1",
            "root",
            Some("root"),
            "后端接口",
            2,
            TaskState::Completed,
        );
        c1.current_assignment = Some("a1".into());

        let grand = make_task(
            "g1",
            "root",
            Some("c1"),
            "数据库迁移",
            4,
            TaskState::NotStarted,
        );
        // Same timestamp tie-breaker falls back to task_id order.
        let grand_b = make_task(
            "g2",
            "root",
            Some("c1"),
            "接口联调",
            4,
            TaskState::NotStarted,
        );
        let outside = make_task(
            "outside",
            "other-root",
            None,
            "外部任务",
            0,
            TaskState::Completed,
        );

        let tasks = vec![c2, grand_b, root, c1, grand, outside];
        let assignments = vec![make_assignment("a1", "c1", "node-1")];
        let dag = build_task_dag(&tasks, &assignments, Some("root"));

        assert_eq!(dag.total, 5);
        assert_eq!(dag.completed, 1);
        assert_eq!(dag.running, 1);
        assert_eq!(dag.waiting_dependencies, 1);
        assert_eq!(dag.waiting_user, 0);
        assert_eq!(dag.percent, 20);
        assert_eq!(dag.roots.len(), 1);
        assert_eq!(dag.roots[0].task.task_id, "root");
        assert_eq!(
            dag.roots[0].dependency_titles,
            vec!["前端页面", "外部任务", "missing-id"]
        );

        let flat_ids_and_depths: Vec<(&str, usize)> = dag
            .flat
            .iter()
            .map(|node| (node.task.task_id.as_str(), node.depth))
            .collect();
        assert_eq!(
            flat_ids_and_depths,
            vec![("root", 0), ("c1", 1), ("g1", 2), ("g2", 2), ("c2", 1)]
        );
        assert_eq!(
            dag.roots[0].children[0]
                .assignment
                .as_ref()
                .map(|a| a.execution_node.as_str()),
            Some("node-1")
        );
        assert_eq!(dag.roots[0].children[1].dependency_titles, vec!["后端接口"]);
    }

    #[test]
    fn parent_outside_scope_becomes_root() {
        let external_parent = make_task(
            "ext",
            "other-root",
            None,
            "外部父任务",
            1,
            TaskState::Completed,
        );
        let scoped_child = make_task(
            "child",
            "scoped-root",
            Some("ext"),
            "子任务",
            2,
            TaskState::Running,
        );
        let dag = build_task_dag(&[external_parent, scoped_child], &[], Some("scoped-root"));
        assert_eq!(dag.total, 1);
        assert_eq!(dag.roots.len(), 1);
        assert_eq!(dag.roots[0].task.task_id, "child");
        assert_eq!(dag.roots[0].depth, 0);
        assert_eq!(dag.flat.len(), 1);
    }

    #[test]
    fn handles_orphan_and_parent_cycles_safely() {
        let a = make_task("a", "r", Some("b"), "任务 A", 1, TaskState::Running);
        let b = make_task("b", "r", Some("a"), "任务 B", 2, TaskState::NotStarted);
        let self_loop = make_task("c", "r", Some("c"), "自环 C", 3, TaskState::NotStarted);

        let dag = build_task_dag(&[b, self_loop, a], &[], Some("r"));
        assert_eq!(dag.total, 3);
        assert_eq!(dag.flat.len(), 3);
        assert_eq!(dag.roots.len(), 2);
        assert_eq!(dag.roots[0].task.task_id, "a");
        assert_eq!(dag.roots[0].depth, 0);
        assert_eq!(dag.roots[0].children.len(), 1);
        assert_eq!(dag.roots[0].children[0].task.task_id, "b");
        assert_eq!(dag.roots[0].children[0].depth, 1);
        assert_eq!(dag.roots[1].task.task_id, "c");
        assert_eq!(dag.roots[1].depth, 0);
    }

    #[test]
    fn counts_update_pending_as_running_and_needs_reconciliation_as_waiting_user() {
        let tasks = vec![
            make_task("t1", "r", None, "已完成任务", 1, TaskState::Completed),
            make_task("t2", "r", None, "执行中任务", 2, TaskState::Running),
            make_task(
                "t3",
                "r",
                None,
                "更新待承接任务",
                3,
                TaskState::UpdatePending,
            ),
            make_task(
                "t4",
                "r",
                None,
                "等待依赖任务",
                4,
                TaskState::WaitingDependencies,
            ),
            make_task("t5", "r", None, "等待用户任务", 5, TaskState::WaitingUser),
            make_task(
                "t6",
                "r",
                None,
                "结果待确认任务",
                6,
                TaskState::NeedsReconciliation,
            ),
        ];
        let dag = build_task_dag(&tasks, &[], Some("r"));
        assert_eq!(dag.total, 6);
        assert_eq!(dag.completed, 1);
        assert_eq!(dag.running, 2);
        assert_eq!(dag.waiting_dependencies, 1);
        assert_eq!(dag.waiting_user, 2);
        assert_eq!(dag.percent, 17);
        assert_eq!(
            task_dag_progress_summary(&dag),
            "已完成 1/6 · 执行中 2 · 等待依赖 1 · 待确认 2"
        );
    }

    #[test]
    fn progress_summary_omits_zero_parts() {
        let empty = TaskDagSummary {
            roots: vec![],
            flat: vec![],
            total: 3,
            completed: 1,
            running: 1,
            waiting_dependencies: 1,
            waiting_user: 0,
            percent: 33,
        };
        assert_eq!(
            task_dag_progress_summary(&empty),
            "已完成 1/3 · 执行中 1 · 等待依赖 1"
        );

        let waiting_only = TaskDagSummary {
            roots: vec![],
            flat: vec![],
            total: 2,
            completed: 2,
            running: 0,
            waiting_dependencies: 0,
            waiting_user: 1,
            percent: 100,
        };
        assert_eq!(
            task_dag_progress_summary(&waiting_only),
            "已完成 2/2 · 待确认 1"
        );

        let completed_only = TaskDagSummary {
            roots: vec![],
            flat: vec![],
            total: 2,
            completed: 2,
            running: 0,
            waiting_dependencies: 0,
            waiting_user: 0,
            percent: 100,
        };
        assert_eq!(task_dag_progress_summary(&completed_only), "已完成 2/2");
    }

    #[test]
    fn subtitle_fallback_and_provider_display_names() {
        assert_eq!(task_dag_node_subtitle(None, None, None), "所属 Bot 未加载");
        assert_eq!(
            task_dag_node_subtitle(Some("后端"), Some("Mac"), Some("antigravity")),
            "后端 · Mac · Antigravity"
        );
        assert_eq!(
            task_dag_node_subtitle(Some("助手"), None, Some("claude")),
            "助手 · Claude Code"
        );
        assert_eq!(
            task_dag_node_subtitle(Some("助手"), Some(""), Some("")),
            "助手"
        );
        assert_eq!(provider_display_name(Some("codex")), Some("Codex"));
        assert_eq!(provider_display_name(Some("cursor")), Some("Cursor"));
        assert_eq!(provider_display_name(Some("claude")), Some("Claude Code"));
        assert_eq!(provider_display_name(Some("pi")), Some("pi"));
        assert_eq!(provider_display_name(Some("opencode")), Some("opencode"));
        assert_eq!(
            provider_display_name(Some("antigravity")),
            Some("Antigravity")
        );
        assert_eq!(provider_display_name(Some("custom")), Some("custom"));
        assert_eq!(provider_display_name(Some("")), None);
        assert_eq!(provider_display_name(None), None);
    }

    #[test]
    fn task_state_labels_match_descriptor() {
        assert_eq!(task_state_label(TaskState::NotStarted), "未开始");
        assert_eq!(task_state_label(TaskState::Running), "执行中");
        assert_eq!(task_state_label(TaskState::WaitingDependencies), "等待依赖");
        assert_eq!(task_state_label(TaskState::WaitingUser), "等待你决定");
        assert_eq!(task_state_label(TaskState::UpdatePending), "更新待承接");
        assert_eq!(task_state_label(TaskState::StopPending), "停止待确认");
        assert_eq!(
            task_state_label(TaskState::NeedsReconciliation),
            "结果待确认"
        );
        assert_eq!(task_state_label(TaskState::Completed), "已完成");
        assert_eq!(task_state_label(TaskState::Cancelled), "已取消");
        assert_eq!(task_state_label(TaskState::Deferred), "稍后处理");
    }

    #[test]
    fn ui_task_round_trip_preserves_created_at_ms_and_provider() {
        let mut original = make_task("t1", "r", None, "前端", 42, TaskState::Running);
        original.provider = Some("antigravity".into());
        let ui_task = crate::ui::Task::from(original);
        assert_eq!(ui_task.created_at_ms, 42);
        assert_eq!(ui_task.provider.as_deref(), Some("antigravity"));
        let adapted = super::to_protocol_task(&ui_task);
        assert_eq!(adapted.created_at_ms, 42);
        assert_eq!(adapted.provider.as_deref(), Some("antigravity"));
        assert_eq!(adapted.state, TaskState::Running);
    }
}
