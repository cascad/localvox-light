//! Bounded client history and pure projection into operation groups.
use localvox_light_client::{safe_text, DisplayCommand, JournalEntry, JournalPage, StageStatus};
use std::collections::{HashMap, HashSet};
mod outline;
pub use outline::{stage_name, NodeKind};

const MAX_EVENTS: usize = 5000;
const MAX_BYTES: usize = 4 * 1024 * 1024;
#[derive(Default)]
pub struct Journal {
    pub entries: Vec<JournalEntry>,
    pub after: String,
    pub before: Option<String>,
    pub has_more: bool,
    pub truncated: bool,
    pub discarded: usize,
    pub dropped_verbose: u64,
    pub follow: bool,
    /// End explicitly follows the bottom. A fresh live view starts at the plan.
    pub tail_view: bool,
    pub unseen: usize,
    pub expanded: HashSet<String>,
    pub collapsed: HashSet<String>,
    pub tail_gap: bool,
    pub filter: String,
    pub reset_notice: bool,
    received: HashSet<String>,
}
#[derive(Clone, Default)]
pub struct Group {
    pub source_parent: Option<String>,
    pub scope: Option<String>,
    pub role: Option<String>,
    pub kind: NodeKind,
    pub depth: usize,
    pub default_open: bool,
    pub snapshot: bool,
    pub children: usize,
    pub issues: usize,
    pub done: Option<u32>,
    pub total: Option<u32>,
    pub note: Option<String>,
    pub operation: Option<String>,
    pub parent: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub elapsed_sec: Option<f64>,
    pub id: String,
    pub run: String,
    pub stage: String,
    pub label: String,
    pub command: Option<DisplayCommand>,
    pub ended: bool,
    pub status: String,
    pub at: String,
    pub first_at: String,
    pub details: Vec<JournalEntry>,
}
impl Journal {
    pub fn new() -> Self {
        Self {
            follow: true,
            ..Default::default()
        }
    }
    pub fn merge(&mut self, page: JournalPage, prepend: bool) {
        // A rotated file returns its current tail even to a backwards request.
        // Its continuation must replace the old tail cursor as well.
        let prepend = prepend && !page.reset;
        if page.reset {
            self.entries.clear();
            self.expanded.clear();
            self.collapsed.clear();
            self.before = None;
            self.received.clear();
            self.tail_gap = false;
            self.after.clear();
            self.truncated = false;
            self.unseen = 0;
            self.reset_notice = true;
        }
        if self.after.is_empty() || page.reset {
            self.before = page.truncated.then(|| page.previous_cursor.clone());
        }
        if prepend {
            self.before = page.truncated.then(|| page.previous_cursor.clone());
        } else {
            self.after = page.next_cursor.clone();
        }
        let added = page
            .events
            .iter()
            .filter(|e| !self.received.contains(&e.id))
            .count();
        if !self.follow && !prepend && !page.reset {
            self.unseen = self.unseen.saturating_add(added);
        }
        for e in &page.events {
            self.received.insert(e.id.clone());
        }
        if self.received.len() > MAX_EVENTS * 2 {
            self.received = self
                .entries
                .iter()
                .chain(&page.events)
                .map(|e| e.id.clone())
                .collect();
        }
        self.has_more = page.has_more;
        self.truncated |= page.truncated || page.discarded > 0 || page.dropped_verbose > 0;
        self.discarded = page.discarded;
        self.dropped_verbose = page.dropped_verbose;
        if self.tail_gap && !prepend && !page.reset {
            return;
        }
        let old = self.entries.clone();
        let combined = if prepend {
            page.events
                .into_iter()
                .chain(std::mem::take(&mut self.entries))
                .collect::<Vec<_>>()
        } else {
            self.entries
                .drain(..)
                .chain(page.events)
                .collect::<Vec<_>>()
        };
        let mut seen = HashSet::new();
        self.entries = combined
            .into_iter()
            .filter(|e| seen.insert(e.id.clone()))
            .collect();
        let mut bytes = 0;
        let mut count = 0;
        let ordered: Box<dyn Iterator<Item = &JournalEntry>> = if prepend {
            Box::new(self.entries.iter())
        } else {
            Box::new(self.entries.iter().rev())
        };
        for e in ordered.take(MAX_EVENTS) {
            let size = serde_json::to_vec(e).map(|v| v.len()).unwrap_or(MAX_BYTES);
            if bytes + size > MAX_BYTES {
                break;
            }
            bytes += size;
            count += 1;
        }
        if count < self.entries.len() {
            self.truncated = true;
            if prepend {
                self.entries.truncate(count);
                self.tail_gap = true;
            } else if !self.follow {
                self.entries = old;
                self.tail_gap = true;
            } else {
                self.entries.drain(..self.entries.len() - count);
                self.before = self.entries.first().map(|e| e.id.clone());
            }
        }
        // Fold state is pruned against the complete projection by the owner:
        // planned stages can exist before their first journal event.
    }
    pub fn groups(&self) -> Vec<Group> {
        let mut indices = HashMap::new();
        let mut groups: Vec<Group> = vec![];
        for e in &self.entries {
            let id = format!(
                "{}/{}",
                e.run,
                e.operation
                    .as_deref()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!(
                        "{}stage:{}",
                        e.scope
                            .as_ref()
                            .map(|s| format!("{s}/"))
                            .unwrap_or_default(),
                        e.stage
                    ))
            );
            let index = *indices.entry(id.clone()).or_insert_with(|| {
                groups.push(Group {
                    scope: e.scope.clone(),
                    role: e.role.clone(),
                    id,
                    operation: e.operation.clone(),
                    parent: e.parent.clone(),
                    run: e.run.clone(),
                    stage: safe_text(&e.stage),
                    label: safe_text(&e.label),
                    first_at: e.at.clone(),
                    ..Default::default()
                });
                groups.len() - 1
            });
            let g = &mut groups[index];
            g.done = e.done.or(g.done);
            g.total = e.total.or(g.total);
            if e.parent.is_some() {
                g.parent = e.parent.clone();
            }
            if let Some(command) = &e.command {
                g.command = Some(command.clone());
            }
            // On a partial page the first running mark may be a heartbeat.
            // A preceding terminal mark establishes the next attempt boundary.
            if e.kind == "stage" && e.operation.is_none() {
                match e.status.as_deref() {
                    Some("running") if g.status != "running" => {
                        // Only a server page with its continuation cursor can establish
                        // that the beginning of the file was actually loaded.
                        let complete =
                            !self.after.is_empty() && !self.truncated && self.before.is_none();
                        g.started_at = (complete || g.ended_at.is_some()).then(|| e.at.clone());
                        g.ended_at = None;
                    }
                    Some("done" | "failed" | "invalid" | "cancelled" | "skipped") => {
                        g.ended_at = Some(e.at.clone());
                    }
                    _ => {}
                }
            }
            if e.kind == "operation_start" {
                g.label = safe_text(&e.label);
                g.status = "running".into();
                g.started_at = Some(e.at.clone());
            }
            if e.kind == "operation_end" {
                g.ended = true;
                g.ended_at = Some(e.at.clone());
                g.elapsed_sec = e.elapsed_sec;
            }
            if let Some(status) = &e.status {
                g.status = status.clone();
            }
            if e.text.is_some()
                && (e.kind != "operation_end"
                    || matches!(e.status.as_deref(), Some("failed" | "invalid")))
            {
                g.details.push(e.clone());
            }
            g.at = e.at.clone();
        }
        groups
    }
    pub fn visible_groups(&self) -> Vec<Group> {
        self.view(&localvox_light_client::Progress::default())
    }
    pub fn toggle(&mut self, index: usize) {
        if let Some(g) = self.visible_groups().get(index) {
            self.set_open(&g.id, !self.is_open(g));
        }
    }
    pub fn is_open(&self, group: &Group) -> bool {
        self.expanded.contains(&group.id)
            || group.default_open && !self.collapsed.contains(&group.id)
    }
    pub fn set_open(&mut self, id: &str, open: bool) {
        if open {
            self.collapsed.remove(id);
            self.expanded.insert(id.into());
        } else {
            self.expanded.remove(id);
            self.collapsed.insert(id.into());
        }
    }
}
impl Group {
    pub fn text(&self) -> String {
        let mut lines = vec![
            format!("Идентификатор: {}", self.id),
            format!("Запуск {} · этап {}", self.run, self.stage),
            format!("{} · {} · {}", self.label, self.state(), self.at),
        ];
        if let Some(seconds) = self
            .elapsed_sec
            .filter(|value| value.is_finite() && *value >= 0.0)
        {
            lines.push(format!("Длительность {seconds:.3} с"));
        }
        if let (Some(done), Some(total)) = (self.done, self.total) {
            lines.push(format!("Обработано {done}/{total}"));
        }
        if let Some(parent) = self.source_parent.as_ref().or(self.parent.as_ref()) {
            lines.push(format!("Родитель: {parent}"));
        }
        if let Some(note) = &self.note {
            lines.push(note.clone());
        }
        if let Some(command) = &self.command {
            let mut line = command.program.clone();
            for argument in &command.args {
                line.push(' ');
                line.push_str(&argument.name);
                if let Some(value) = &argument.value {
                    line.push(' ');
                    line.push_str(value);
                }
            }
            lines.push(line);
        }
        lines.extend(self.details.iter().filter_map(|entry| entry.text.clone()));
        safe_text(&lines.join("\n"))
    }

    /// Progress carries the real attempt boundaries even when the journal page starts
    /// at a heartbeat. Only attach them to that exact run/attempt, never to a child op.
    pub fn stage_timing<'a>(
        &self,
        run: Option<&str>,
        stages: &'a [StageStatus],
    ) -> Option<&'a StageStatus> {
        if self.operation.is_some() || self.run.is_empty() || run != Some(self.run.as_str()) {
            return None;
        }
        let stage = stages
            .iter()
            .find(|s| s.stage == self.stage && s.state == self.status)?;
        let start = chrono::DateTime::parse_from_rfc3339(stage.started_at.as_deref()?).ok()?;
        let signal = chrono::DateTime::parse_from_rfc3339(&self.at).ok()?;
        if signal < start {
            return None;
        }
        if stage.state == "running" && stage.ended_at.is_none() {
            return Some(stage);
        }
        if matches!(
            stage.state.as_str(),
            "done" | "failed" | "cancelled" | "invalid" | "skipped"
        ) && stage.ended_at.as_deref() == Some(self.at.as_str())
        {
            return Some(stage);
        }
        None
    }
    pub fn state(&self) -> &str {
        if self.ended
            && !matches!(
                self.status.as_str(),
                "failed" | "invalid" | "done" | "cancelled"
            )
        {
            "ended"
        } else {
            &self.status
        }
    }
    pub fn hidden_lines(&self) -> usize {
        self.details
            .iter()
            .filter(|e| !matches!(e.status.as_deref(), Some("failed" | "invalid")))
            .map(|e| e.text.as_deref().unwrap_or("").split('\n').count())
            .sum()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_stage_uses_matching_snapshot_without_treating_tail_heartbeat_as_start() {
        let mut j = Journal::new();
        j.entries = vec![
            JournalEntry {
                id: "beat".into(),
                run: "r".into(),
                stage: "summary".into(),
                kind: "stage".into(),
                status: Some("running".into()),
                at: "2026-11-10T22:25:14+03:00".into(),
                ..Default::default()
            },
            JournalEntry {
                id: "end".into(),
                run: "r".into(),
                stage: "summary".into(),
                kind: "stage".into(),
                status: Some("done".into()),
                at: "2026-11-10T22:28:02+03:00".into(),
                ..Default::default()
            },
        ];
        let g = j.groups().remove(0);
        assert!(g.started_at.is_none());
        let mut stages = vec![StageStatus {
            stage: "summary".into(),
            state: "done".into(),
            started_at: Some("2026-11-10T22:21:43+03:00".into()),
            ended_at: Some(g.at.clone()),
            ..Default::default()
        }];
        assert_eq!(
            g.stage_timing(Some("r"), &stages).unwrap().started_at,
            stages[0].started_at
        );
        assert!(g.stage_timing(Some("other"), &stages).is_none());
        assert!(g.stage_timing(None, &stages).is_none());
        let child = Group {
            operation: Some("child".into()),
            ..g.clone()
        };
        assert!(child.stage_timing(Some("r"), &stages).is_none());
        stages[0].ended_at = Some("2026-11-10T22:28:03+03:00".into());
        assert!(
            g.stage_timing(Some("r"), &stages).is_none(),
            "another attempt's end must not match"
        );
        stages[0].ended_at = Some(g.at.clone());
        stages[0].started_at = None;
        assert!(g.stage_timing(Some("r"), &stages).is_none());
        stages[0].started_at = Some("2026-11-10T22:29:00+03:00".into());
        assert!(g.stage_timing(Some("r"), &stages).is_none());
    }

    #[test]
    fn running_stage_never_borrows_start_from_a_later_retry() {
        let mut g = Group {
            run: "r".into(),
            stage: "summary".into(),
            status: "running".into(),
            at: "2026-11-10T22:25:14+03:00".into(),
            ..Default::default()
        };
        let mut stages = vec![StageStatus {
            stage: "summary".into(),
            state: "running".into(),
            started_at: Some("2026-11-10T22:26:00+03:00".into()),
            ..Default::default()
        }];
        assert!(g.stage_timing(Some("r"), &stages).is_none());
        g.at = "2026-11-10T22:26:01+03:00".into();
        assert!(g.stage_timing(Some("r"), &stages).is_some());
        stages[0].started_at = Some("invalid".into());
        assert!(g.stage_timing(Some("r"), &stages).is_none());
    }
    #[test]
    fn replay_is_idempotent_and_reset_drops_old_runs() {
        let mut j = Journal::new();
        let e = JournalEntry {
            id: "a".into(),
            ..Default::default()
        };
        j.merge(
            JournalPage {
                events: vec![e.clone()],
                ..Default::default()
            },
            false,
        );
        j.merge(
            JournalPage {
                events: vec![e],
                ..Default::default()
            },
            false,
        );
        assert_eq!(j.entries.len(), 1);
        j.merge(
            JournalPage {
                reset: true,
                ..Default::default()
            },
            false,
        );
        assert!(j.entries.is_empty());
    }
    #[test]
    fn reset_during_backwards_read_replaces_both_cursors_and_old_notices() {
        let mut j = Journal::new();
        j.after = "old-tail".into();
        j.before = Some("old-head".into());
        j.truncated = true;
        j.unseen = 100;
        j.follow = false;
        j.merge(
            JournalPage {
                reset: true,
                next_cursor: "new-tail".into(),
                events: vec![JournalEntry {
                    id: "new".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            true,
        );
        assert_eq!(j.after, "new-tail");
        assert!(j.before.is_none());
        assert_eq!(j.unseen, 0);
        assert!(!j.truncated && !j.tail_gap);
        assert!(j.reset_notice);
        assert_eq!(j.entries[0].id, "new");
    }
    #[test]
    fn exactly_35_lines_are_independently_collapsible() {
        let mut j = Journal::new();
        j.entries = (0..35)
            .map(|i| JournalEntry {
                id: i.to_string(),
                run: "r".into(),
                operation: Some("o".into()),
                text: Some(format!("line{i}")),
                ..Default::default()
            })
            .collect();
        assert_eq!(j.groups()[0].hidden_lines(), 35);
        j.toggle(1); // open the stage before selecting its operation
        let index = j
            .visible_groups()
            .iter()
            .position(|g| g.id == "r/o")
            .unwrap();
        j.toggle(index);
        assert!(j.expanded.contains("r/o"));
        j.toggle(index);
        assert!(!j.expanded.contains("r/o"));
    }
    #[test]
    fn ending_an_operation_does_not_accept_an_artifact() {
        let mut j = Journal::new();
        j.entries = vec![
            JournalEntry {
                kind: "operation_start".into(),
                operation: Some("o".into()),
                ..Default::default()
            },
            JournalEntry {
                kind: "operation_end".into(),
                operation: Some("o".into()),
                ..Default::default()
            },
        ];
        assert_eq!(j.groups()[0].state(), "ended");
        j.entries.last_mut().unwrap().status = Some("cancelled".into());
        assert_eq!(j.groups()[0].state(), "cancelled");
    }
    #[test]
    fn paused_reader_survives_eviction_and_replay_is_not_new() {
        let mut j = Journal::new();
        let page = JournalPage {
            events: (0..5000)
                .map(|i| JournalEntry {
                    id: i.to_string(),
                    run: "r".into(),
                    operation: Some("o".into()),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        j.merge(page.clone(), false);
        j.follow = false;
        j.expanded.insert("r/o".into());
        j.merge(page, false);
        assert_eq!(j.unseen, 0);
        j.merge(
            JournalPage {
                events: vec![JournalEntry {
                    id: "5000".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            false,
        );
        assert!(j.tail_gap);
        assert_eq!(j.entries[0].id, "0");
        assert_eq!(j.unseen, 1);
        assert!(j.expanded.contains("r/o"));
    }
    #[test]
    fn earlier_page_survives_a_full_cache() {
        let mut j = Journal::new();
        j.merge(
            JournalPage {
                events: (100..5100)
                    .map(|i| JournalEntry {
                        id: i.to_string(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            false,
        );
        j.follow = false;
        j.merge(
            JournalPage {
                events: (0..100)
                    .map(|i| JournalEntry {
                        id: i.to_string(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            true,
        );
        assert_eq!(j.entries[0].id, "0");
        assert_eq!(j.entries.last().unwrap().id, "4999");
        assert!(j.tail_gap);
    }
    #[test]
    fn byte_budget_is_independent_of_the_item_limit() {
        let mut j = Journal::new();
        j.merge(
            JournalPage {
                events: (0..1500)
                    .map(|i| JournalEntry {
                        id: i.to_string(),
                        text: Some("ж".repeat(3000)),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            false,
        );
        assert!(j.entries.len() < 1500);
        assert!(
            j.entries
                .iter()
                .map(|e| serde_json::to_vec(e).unwrap().len())
                .sum::<usize>()
                <= MAX_BYTES
        );
    }
}
