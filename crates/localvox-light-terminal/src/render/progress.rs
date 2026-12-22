//! Overview of the selected run. The outline owns selection and expansion.
use super::*;
use crate::journal::{stage_name, Group};
use localvox_light_client::{Execution, StageStatus};

fn elapsed(at: Option<&str>, clock: i64) -> Option<String> {
    let start = chrono::DateTime::parse_from_rfc3339(at?)
        .ok()?
        .timestamp_millis();
    (start <= clock).then(|| timecode((clock - start) as f64 / 1000.0))
}

fn retry(e: &Execution) -> bool {
    e.state == "retry_wait" || (e.state == "queued" && e.error.is_some())
}

fn active_step(a: &App, e: &Execution) -> Option<String> {
    let active = e.current.as_deref().or_else(|| {
        a.progress
            .stages
            .iter()
            .find(|s| s.state == "running")
            .map(|s| s.stage.as_str())
    })?;
    let steps = a
        .progress
        .stages
        .iter()
        .filter(|s| s.state != "skipped" && s.disposition.as_deref() != Some("reused"))
        .collect::<Vec<_>>();
    let step = steps.iter().position(|s| s.stage == active)?;
    Some(format!(
        "{} · этап {} из {}",
        safe_label(stage_name(active)),
        step + 1,
        steps.len()
    ))
}

fn headline(a: &App, e: &Execution, t: Theme, clock: i64) -> (String, Color) {
    let (mut text, color) = match e.state.as_str() {
        "done" => ("Обработка завершена".into(), t.ok),
        "failed" => ("Остановлено после ошибки · повтор вручную".into(), t.error),
        "cancelled" => ("Обработка отменена".into(), t.dim),
        "running" => (
            active_step(a, e).unwrap_or_else(|| safe_label(&e.message)),
            t.busy,
        ),
        _ if retry(e) => ("Ожидает повтора".into(), t.busy),
        "queued" => (safe_label(&e.message), t.busy),
        "blocked" | "stalled" | "unavailable" | "attention" => (safe_label(&e.message), t.error),
        _ => (safe_label(&e.message), t.dim),
    };
    if text.is_empty() {
        text = "Ход обработки".into();
    }
    if retry(e) || e.state == "running" {
        if let Some((n, limit)) = e.attempts.zip(e.max_attempts) {
            let number = n.saturating_add(u32::from(retry(e)));
            if number > 1 && number <= limit {
                text.push_str(&format!(" · попытка {number} из {limit}"));
            }
        }
    }
    if matches!(
        e.state.as_str(),
        "queued" | "blocked" | "stalled" | "retry_wait"
    ) || e.state == "running" && active_step(a, e).is_none()
    {
        if let Some(time) = elapsed(e.since.as_deref(), clock) {
            text.push_str(&format!(" · {time}"));
        }
    }
    (text, color)
}

pub(super) fn overview(a: &App, t: Theme, clock: i64, uncertain: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let execution = a.progress.execution.as_ref();
    let (title, color) = if a.progress.queue_error.is_some() {
        ("Очередь недоступна · ~ консоль".into(), t.error)
    } else if uncertain {
        (
            "Текущее выполнение не подтверждено · последние данные".into(),
            t.error,
        )
    } else if let Some(e) = execution {
        headline(a, e, t, clock)
    } else if let Some(active) = active_step(a, &Execution::default()) {
        (active, t.busy)
    } else if a.progress.stages.iter().any(|s| s.state == "failed") {
        ("Ошибка обработки".into(), t.error)
    } else {
        ("Ход обработки".into(), t.label)
    };
    lines.push(Line::from(Span::styled(
        title,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )));
    if let Some(e) = execution.filter(|e| !uncertain && (retry(e) || e.state == "failed")) {
        let cause = e
            .error
            .as_deref()
            .and_then(|v| v.lines().find(|l| !l.trim().is_empty()));
        if let Some(cause) = cause {
            let reason = safe_label(cause);
            let limit = usize::from(document_dimensions(a).0)
                .saturating_sub(19)
                .clamp(16, 95);
            let mut short = reason.chars().take(limit).collect::<String>();
            if short.len() < reason.len() {
                short.push('…');
            }
            lines.push(Line::from(Span::styled(
                format!("Причина отказа · {short}"),
                Style::default().fg(t.error),
            )));
        }
        if let Some(at) = &e.retry_at {
            lines.push(Line::from(Span::styled(
                format!("Повтор не раньше {}", safe_label(at)),
                Style::default().fg(t.dim),
            )));
        }
    }
    if let Some(timing) = &a.progress.timing {
        let duration = |v: Option<f64>| {
            v.filter(|s| s.is_finite() && *s >= 0.0)
                .map(|s| {
                    if timing.stages_sec.is_some() {
                        processing_duration(s)
                    } else {
                        timecode(s)
                    }
                })
                .unwrap_or_else(|| "—".into())
        };
        let queue = timing
            .total_sec
            .zip(timing.processing_sec)
            .filter(|_| timing.stages_sec.is_some())
            .map(|(total, part)| processing_remainder(total, part))
            .or(timing.queue_sec);
        lines.push(Line::from(vec![
            Span::styled(
                format!("Всего {}", duration(timing.total_sec)),
                Style::default().fg(t.ink),
            ),
            Span::styled(
                format!(
                    " · очередь {} · обработка {}",
                    duration(queue),
                    duration(timing.processing_sec)
                ),
                Style::default().fg(t.dim),
            ),
        ]));
    }
    if let Some(p) = &a.progress.partial {
        lines.push(Line::from(Span::styled(
            format!(
                "Во время записи · сохранено {} · распознано {} · текст {}",
                timecode(p.sealed_end_sec),
                timecode(p.stt_end_sec),
                timecode(p.text_end_sec)
            ),
            Style::default().fg(t.dim),
        )));
        lines.push(Line::from(Span::styled(
            "Финализация и сводка ждут остановки и полной расшифровки",
            Style::default().fg(t.dim),
        )));
    }
    if !a.journal.filter.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Фильтр · {}", safe_label(&a.journal.filter)),
            t.heading_style(),
        )));
    }
    if a.journal.unseen > 0
        && (!a.journal.filter.is_empty() || !a.journal.expanded.is_empty() || a.scroll > 0)
    {
        lines.push(Line::from(Span::styled(
            format!("Новых событий {} · End к последним", a.journal.unseen),
            Style::default().fg(t.dim),
        )));
    }
    lines
}

fn status(
    g: &Group,
    state: &str,
    stage: Option<&StageStatus>,
    e: Option<&Execution>,
    uncertain: bool,
    compact: bool,
) -> &'static str {
    let unknown = if compact {
        "неизвестно"
    } else {
        "нет подтверждения"
    };
    let decision = stage.and_then(|s| s.disposition.as_deref());
    let planned = e.is_some_and(|e| e.next.contains(&g.stage));
    let stopped =
        e.is_some_and(|e| matches!(e.state.as_str(), "cancelled" | "failed" | "cancelling"));
    match state {
        "done" if decision == Some("reused") => "уже готово",
        "done" => "готово",
        "running" => "идёт",
        "skipped" => match decision {
            Some("manual") => {
                if compact {
                    "вручную"
                } else {
                    "пропуск · вручную"
                }
            }
            Some("disabled") => {
                if compact {
                    "выключено"
                } else {
                    "пропуск · выключено"
                }
            }
            Some("no_speech") => {
                if compact {
                    "нет речи"
                } else {
                    "пропуск · нет речи"
                }
            }
            Some("not_requested") => {
                if compact {
                    "не выбрано"
                } else {
                    "пропуск · не выбрано"
                }
            }
            _ => "пропущено",
        },
        "failed" => "ошибка",
        "invalid" if compact => "неизвестно",
        "invalid" => "не подтверждено",
        "cancelled" if g.started_at.is_some() => "отменено",
        "cancelled" => "не начат",
        "unconfirmed" => unknown,
        "events" => "операции",
        _ if stopped => "не начат",
        _ if uncertain => unknown,
        _ if planned && e.is_some_and(|e| e.next.first() == Some(&g.stage) && retry(e)) => {
            "ждёт повтора"
        }
        _ if planned
            && e.is_some_and(|e| e.state == "queued" && e.next.first() == Some(&g.stage)) =>
        {
            "в очереди"
        }
        _ if planned
            && e.is_some_and(|e| {
                matches!(e.state.as_str(), "running" | "queued" | "retry_wait")
            }) =>
        {
            "в плане"
        }
        "blocked" => "заблокирован",
        _ => "не начат",
    }
}

pub(super) struct Table {
    name: usize,
    status: usize,
}
impl Table {
    pub fn new(width: u16) -> Self {
        let width = usize::from(width);
        let name = if width >= 55 { 23 } else { 16 };
        Self {
            name,
            status: width.saturating_sub(name + 13).clamp(13, 27),
        }
    }
    pub fn heading(&self, g: &Group) -> String {
        let title = match g.scope.as_deref() {
            Some("final") if self.name < 23 => "После остановки",
            Some("recording") if self.name < 23 => "Во время записи",
            Some("final") => "Этап · После остановки",
            Some("recording") => "Этап · Во время записи",
            Some("import") => "Этап · Импорт",
            _ if !g.first_at.is_empty() && self.name >= 23 => "Этап · без контекста",
            _ => "Этап",
        };
        format!(
            "  {:<w$}{:<s$}Время",
            title,
            "Состояние",
            w = self.name,
            s = self.status
        )
    }
    pub fn row(
        &self,
        a: &App,
        t: Theme,
        g: &Group,
        state: &str,
        seconds: Option<f64>,
        uncertain: bool,
    ) -> Vec<Span<'static>> {
        let stage = g
            .snapshot
            .then(|| a.progress.stages.iter().find(|s| s.stage == g.stage))
            .flatten();
        let execution = a.progress.execution.as_ref().filter(|_| g.snapshot);
        let label = match (self.name, g.stage.as_str()) {
            (16, "download") => "Скачивание",
            (16, "extract") => "Аудио",
            _ => &g.label,
        };
        let label = safe_label(label);
        let value = status(g, state, stage, execution, uncertain, self.status < 21);
        let reused = stage.is_some_and(|s| s.disposition.as_deref() == Some("reused"));
        let time = if reused {
            "—".into()
        } else if seconds.is_some() {
            journal_duration(seconds)
        } else if matches!(
            state,
            "done" | "failed" | "invalid" | "running" | "unconfirmed"
        ) {
            "неизв.".into()
        } else {
            "—".into()
        };
        let color = match state {
            "running" => t.focus,
            "done" => t.ok,
            "failed" | "invalid" => t.error,
            _ => t.dim,
        };
        let mut spans = vec![
            Span::styled(
                format!("{} ", state_symbol(state, t.ascii)),
                Style::default().fg(color),
            ),
            Span::styled(
                format!("{:<w$}", label, w = self.name),
                Style::default().fg(if state == "skipped" { t.dim } else { t.ink }),
            ),
            Span::styled(
                format!(
                    "{:<w$}",
                    value,
                    w = self.status.max(value.chars().count() + 1)
                ),
                Style::default().fg(color),
            ),
            Span::styled(time, Style::default().fg(color)),
        ];
        if state == "running" {
            if let Some((done, total)) = g.done.zip(g.total) {
                spans.push(Span::styled(
                    format!(" · {done}/{total}"),
                    Style::default().fg(t.focus),
                ));
            }
            if let Some(age) = elapsed(stage.and_then(|s| s.updated_at.as_deref()), a.wall_ms) {
                spans.push(Span::styled(
                    format!(" · сигнал {age} назад"),
                    Style::default().fg(t.dim),
                ));
            }
        }
        spans
    }
}

pub(super) fn history_context(g: &Group, t: Theme) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(safe_label(&g.label), t.heading_style())];
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(&g.first_at) {
        spans.push(Span::styled(
            format!(" · {}", date.format("%d.%m.%Y %H:%M %:z")),
            Style::default().fg(t.ink),
        ));
    }
    if g.issues > 0 {
        let stage = g
            .note
            .as_deref()
            .map(|name| format!(" · {}", safe_label(name)))
            .unwrap_or_default();
        spans.push(Span::styled(
            format!(" · ошибка{stage}"),
            Style::default().fg(t.error),
        ));
    }
    if g.elapsed_sec.is_some() {
        spans.push(Span::styled(
            format!(" · измерено {}", journal_duration(g.elapsed_sec)),
            Style::default().fg(t.dim),
        ));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn sample() -> App {
        let mut a = App {
            tab: Tab::Progress,
            focus: 2,
            viewport: (160, 36),
            current: Some("fixture".into()),
            ..Default::default()
        };
        a.progress = serde_json::from_value(serde_json::json!({
            "execution":{"run":"third","scope":"import","state":"running","current":"punctuation","next":["summary"]},
            "timing":{"queue_sec":3.8,"processing_sec":123.1,"total_sec":126.9,"stages_sec":110.1},
            "stages":[
                {"stage":"download","state":"done","disposition":"reused","started_at":"2026-10-01T20:30:00Z","ended_at":"2026-10-01T20:35:00Z"},
                {"stage":"extract","state":"done","disposition":"reused"},
                {"stage":"transcribe","state":"done","started_at":"2026-11-25T18:48:00Z","ended_at":"2026-11-25T18:48:06Z"},
                {"stage":"punctuation","state":"running","started_at":"2026-11-25T18:48:07Z"},
                {"stage":"refine","state":"skipped","disposition":"manual"},
                {"stage":"cleanup","state":"skipped","disposition":"disabled"},
                {"stage":"summary","state":"blocked"}
            ]
        })).unwrap();
        a.wall_ms = chrono::DateTime::parse_from_rfc3339("2026-11-25T18:48:30Z")
            .unwrap()
            .timestamp_millis();
        for (run, minute) in [("first", "44"), ("second", "45")] {
            for (status, second) in [("running", "10"), ("running", "13"), ("failed", "20")] {
                a.journal.entries.push(localvox_light_client::JournalEntry {
                    id: format!("{run}-{second}"),
                    run: run.into(),
                    scope: Some("import".into()),
                    stage: "download".into(),
                    kind: "stage".into(),
                    status: Some(status.into()),
                    at: format!("2026-11-25T18:{minute}:{second}Z"),
                    text: Some(format!("journal {run}")),
                    ..Default::default()
                });
            }
        }
        let events = std::mem::take(&mut a.journal.entries);
        a.journal.merge(
            localvox_light_client::JournalPage {
                events,
                next_cursor: "tail".into(),
                ..Default::default()
            },
            false,
        );
        a
    }

    fn screen(a: &App) -> String {
        journal_lines(a, Theme::for_app(a))
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn current_step_precedes_a_folded_history_at_both_widths() {
        let mut a = sample();
        for (width, list) in [(160, 27), (95, 55)] {
            a.viewport = (width, 36);
            a.preferences.list_width = list;
            let t = Theme::for_app(&a);
            let rows = journal_lines(&a, t);
            let text = screen(&a);
            assert!(text.starts_with("Пунктуация · этап 2 из 3"), "{text}");
            assert!(
                text.contains("вручную") && text.contains("выключено") && text.contains("в плане")
            );
            assert!(text.contains("уже готово") && !text.contains("05:00"));
            assert!(
                text.contains("Предыдущие запуски (2) · 2 с ошибками")
                    && !text.contains("journal first")
            );
            let active = rows
                .iter()
                .find(|line| line.to_string().contains("00:23"))
                .unwrap();
            assert_eq!(active.width(), usize::from(document_dimensions(&a).0));
            assert_eq!(active.style.bg, Some(t.selection));
            assert!(active.style.add_modifier.contains(Modifier::BOLD));
            assert!(
                rows.iter()
                    .skip(2)
                    .take(8)
                    .all(|row| row.width() <= usize::from(document_dimensions(&a).0)),
                "{text}"
            );
            let mut terminal = Terminal::new(TestBackend::new(width, 36)).unwrap();
            terminal.draw(|f| draw(f, &a)).unwrap();
            insta::assert_debug_snapshot!(
                format!("active_plan_{width}"),
                terminal.backend().buffer()
            );
        }
        a.progress.execution.as_mut().unwrap().state = "done".into();
        for (index, end) in [(3, "2026-11-25T18:48:30Z"), (6, "2026-11-25T18:49:40Z")] {
            a.progress.stages[index].state = "done".into();
            a.progress.stages[index].ended_at = Some(end.into());
        }
        let text = screen(&a);
        assert!(text
            .starts_with("Обработка завершена\nВсего 2:06.9 · очередь 0:03.8 · обработка 2:03.1"));
        assert!(!text.contains("следующих этапов нет"));
        a.journal.set_open("previous-runs", true);
        a.journal.set_open("context:second/import", true);
        assert!(screen(&a).contains("ошибка · Скачивание источника"));
        assert!(screen(&a).contains("00:10"));
        a.journal.truncated = true;
        assert!(!screen(&a).contains("00:10"));
        assert!(screen(&a).contains("загружено 2"));
    }

    #[test]
    fn automatic_retry_and_final_failure_have_distinct_plans_and_folded_errors() {
        let mut a = sample();
        let e = a.progress.execution.as_mut().unwrap();
        e.state = "queued".into();
        e.current = None;
        e.attempts = Some(1);
        e.max_attempts = Some(3);
        e.error = Some("Нет соединения\nworker detail".into());
        e.next.insert(0, "punctuation".into());
        a.progress.stages[3].state = "queued".into();
        let retry = screen(&a);
        assert!(retry.contains("Ожидает повтора · попытка 2 из 3"));
        assert!(retry.contains("ждёт повтора") && retry.contains("в плане"));
        assert!(retry.contains("Нет соединения") && !retry.contains("worker detail"));
        a.progress.execution.as_mut().unwrap().state = "failed".into();
        a.progress.stages[3].state = "failed".into();
        let failed = screen(&a);
        assert!(
            failed.contains("повтор вручную")
                && failed.contains("не начат")
                && !failed.contains("в плане")
        );
        assert!(!failed.contains("worker detail"));
        a.journal.set_open("third/import/stage:punctuation", true);
        assert!(screen(&a).contains("Подробности ошибки"));
        a.journal
            .set_open("third/import/stage:punctuation/details", true);
        assert!(screen(&a).contains("worker detail"));
    }
}
