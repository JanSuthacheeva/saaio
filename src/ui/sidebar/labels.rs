//! The sidebar's labels: glyphs, steps, state labels and a flow's last note

use ratatui::style::Style;
use ratatui::text::Span;

use super::Sidebar;
use crate::proto::PaneStatus;
use crate::text::merge_request;
use crate::ui::fit;
use crate::view::{FlowView, State, StepStatus};

impl Sidebar<'_> {
    pub(super) fn spinner(&self) -> &'static str {
        let spinner = self.theme.glyphs.spinner;
        spinner[self.spin % spinner.len()]
    }

    pub fn glyph(&self, state: State) -> &'static str {
        let glyphs = &self.theme.glyphs;
        match state {
            State::Working | State::Delegated => self.spinner(),
            State::Waiting => glyphs.waiting,
            State::Idle => glyphs.idle,
            State::Blocked | State::NotResponding => glyphs.blocked,
            State::Done => glyphs.done,
            State::Ended => glyphs.ended,
        }
    }

    /// ●───●───○───○: done steps and the joins they reached in text, the current one in its phase's
    /// color as phase_colors says (step_style), stale ones (done before the flow went back) as done
    /// but faint, the rest faint; all of it in text once finished.
    pub fn steps(&self, flow: &FlowView) -> Vec<Span<'static>> {
        let theme = self.theme;
        let glyphs = &theme.glyphs;
        let mut spans = Vec::new();
        for (index, step) in flow.steps.iter().enumerate() {
            let (glyph, style) = match step.status {
                _ if flow.is_finished() => (glyphs.step_done, theme.ui.text),
                StepStatus::Done => (glyphs.step_done, theme.ui.text),
                StepStatus::Current => (glyphs.step_current, theme.step_style(flow)),
                StepStatus::Open => (glyphs.step_open, theme.ui.faint),
                StepStatus::Stale => (glyphs.step_done, theme.ui.faint),
            };
            spans.push(Span::styled(glyph, style));
            if let Some(next) = flow.steps.get(index + 1) {
                let reached = step.status == StepStatus::Done
                    && matches!(next.status, StepStatus::Done | StepStatus::Current);
                let join = if flow.is_finished() || reached {
                    theme.ui.text
                } else {
                    theme.ui.faint
                };
                spans.push(Span::styled(glyphs.step_join, join));
            }
        }
        spans
    }

    pub fn label(&self, flow: &FlowView) -> Span<'static> {
        let theme = self.theme;
        match (flow.state, flow.merge_request.as_deref()) {
            // The row has no room for the number too; the board and the detail show it.
            (State::Done | State::Ended, Some(_)) if flow.merged => {
                Span::styled("merged", theme.state.done)
            }
            (State::Done | State::Ended, Some(url)) => {
                Span::styled(merge_request(url), theme.ui.faint)
            }
            _ => self.state_label(flow),
        }
    }

    fn state_label(&self, flow: &FlowView) -> Span<'static> {
        let theme = self.theme;
        match flow.state {
            State::Done => Span::styled("done", theme.state.done),
            State::Ended => Span::styled("ended", theme.state.ended),
            State::NotResponding => Span::styled("not responding", theme.state.blocked),
            _ if flow.turn.is_some() => Span::styled("waits turn", theme.ui.muted),
            _ => match (&flow.phase, flow.state) {
                (Some(phase), _) => Span::styled(phase.name().to_string(), theme.ui.text),
                (None, State::Working) => Span::styled("starting", theme.ui.faint),
                (None, State::Waiting) => Span::styled("waiting", theme.state.waiting),
                (None, State::Idle) => Span::styled("idle", theme.ui.muted),
                (None, State::Delegated) => Span::styled("delegated", theme.state.working),
                (None, _) => Span::styled("blocked", theme.state.blocked),
            },
        }
    }

    /// The row under the steps: why the pane is not running, whose run it waits for, what the flow
    /// asks, that its setup failed, who it delegated to, the tool call it runs, or what it last
    /// said.
    pub(super) fn note(
        &self,
        flow: &FlowView,
        status: Option<&PaneStatus>,
    ) -> Option<(String, Style)> {
        let theme = self.theme;
        if let Some(PaneStatus::Failed { reason }) = status {
            return Some((reason.clone(), theme.state.blocked));
        }
        if flow.is_finished() {
            return None;
        }
        if let Some(turn) = &flow.turn {
            let text = format!("after {}: {}", turn.holder, turn.command);
            return Some((text, theme.ui.faint));
        }
        let setup = flow.setup.as_ref().and_then(|run| run.failed.as_deref());
        if let Some(blocker) = &flow.blocker
            && (setup.is_none() || flow.setup_problem().as_ref() != Some(blocker))
        {
            return Some((blocker.clone(), theme.ui.faint));
        }
        if let Some(why) = setup {
            return Some((format!("setup failed: {why}"), theme.state.blocked));
        }
        if let Some(delegate) = &flow.delegate {
            return Some((format!("agent: {delegate}"), theme.ui.faint));
        }
        if let Some(call) = &flow.call {
            let worktree = flow.workspace.as_ref().map(|space| space.path.as_str());
            return Some((fit::shorten(call, worktree, self.home), theme.ui.faint));
        }
        last_note(flow).map(|note| (note, theme.ui.faint))
    }
}

/// What a flow last said that its row does not already show: its last timeline entry, without
/// "started", phase changes and "answered" (the steps and the glyph say those), and without the
/// "idle: " the glyph says too.
pub fn last_note(flow: &FlowView) -> Option<String> {
    let text = flow
        .timeline
        .iter()
        .skip(1)
        .rev()
        .map(|entry| entry.text.as_str())
        .find(|text| !text.starts_with("phase: "))?;
    // An answered question is over; what came before it is no news.
    (text != "answered").then(|| text.strip_prefix("idle: ").unwrap_or(text).to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::config::prefix::Prefix;
    use crate::event::{Event, EventKind, Mode};
    use crate::fixtures;
    use crate::proto::PaneKey;
    use crate::ui::theme::{Palette, Theme};
    use crate::view::{Board, VIEW_VERSION};

    fn empty_board() -> Board {
        Board {
            version: VIEW_VERSION,
            now: 0,
            count: 0,
            needs_you: 0,
            flows: Vec::new(),
        }
    }

    fn sidebar<'a>(
        board: &'a Board,
        theme: &'a Theme,
        changed: &'a HashMap<PaneKey, u64>,
    ) -> Sidebar<'a> {
        Sidebar {
            board,
            panes: &[],
            focus: &PaneKey::Master,
            cursor: None,
            peek: &[],
            master: None,
            master_state: None,
            master_context: None,
            now: 0,
            spin: 0,
            changed,
            home: None,
            prefix: Prefix::default(),
            theme,
        }
    }

    #[test]
    fn says_a_setup_failed_unless_something_more_pressing_shows() {
        let flow = |kinds: Vec<EventKind>| {
            let started = EventKind::Started {
                name: "shop".into(),
                request: "x".into(),
                mode: Mode::Auto,
                phases: None,
                kind: None,
                workflow: None,
                prompt: None,
                merges: true,
            };
            let events: Vec<Event> = std::iter::once(started)
                .chain(kinds)
                .map(|kind| Event::new(0, kind))
                .collect();
            crate::fold::fold(fixtures::flow_id("id"), &events, None, 0).unwrap()
        };
        let failed = || EventKind::Setup {
            failed: Some("Please run composer update".into()),
            log: "/s/setup.log".into(),
        };
        let theme = Theme::from_palette(Palette::SAAIO);
        let board = empty_board();
        let changed = HashMap::new();
        let sidebar = sidebar(&board, &theme, &changed);
        let short = (
            "setup failed: Please run composer update".to_string(),
            theme.state.blocked,
        );

        assert_eq!(
            sidebar.note(&flow(vec![failed()]), None),
            Some(short.clone())
        );
        assert_eq!(
            sidebar.note(&flow(vec![failed(), EventKind::Working]), None),
            Some(short)
        );
        let blocked = flow(vec![
            failed(),
            EventKind::Blocked {
                reason: "tests fail".into(),
            },
        ]);
        assert_eq!(
            sidebar.note(&blocked, None),
            Some(("tests fail".to_string(), theme.ui.faint))
        );
    }

    #[test]
    fn says_a_flow_waits_its_turn_and_after_whom() {
        let started = EventKind::Started {
            name: "shop".into(),
            request: "x".into(),
            mode: Mode::Auto,
            phases: None,
            kind: None,
            workflow: None,
            prompt: None,
            merges: true,
        };
        let waiting = EventKind::TurnWaiting {
            command: "pint".into(),
            holder: "shop-42".into(),
        };
        let events = [started, EventKind::Working, waiting].map(|kind| Event::new(0, kind));
        let flow = crate::fold::fold(fixtures::flow_id("id"), &events, None, 0).unwrap();
        let theme = Theme::from_palette(Palette::SAAIO);
        let board = empty_board();
        let changed = HashMap::new();
        let sidebar = sidebar(&board, &theme, &changed);

        let label = sidebar.label(&flow);
        assert_eq!(label.content, "waits turn");
        assert_eq!(label.style, theme.ui.muted);
        assert_eq!(
            sidebar.glyph(flow.state),
            sidebar.spinner(),
            "it still works"
        );
        let (note, _) = sidebar.note(&flow, None).unwrap();
        assert_eq!(note, "after shop-42: pint");
    }

    #[test]
    fn says_a_merged_merge_request_is_merged() {
        let flow = |kind: EventKind| {
            let started = EventKind::Started {
                name: "shop".into(),
                request: "x".into(),
                mode: Mode::Auto,
                phases: None,
                kind: None,
                workflow: None,
                prompt: None,
                merges: true,
            };
            let events = [started, kind].map(|kind| Event::new(0, kind));
            crate::fold::fold(fixtures::flow_id("id"), &events, None, 0).unwrap()
        };
        let url = || "https://github.com/acme/shop/pull/42".to_string();
        let theme = Theme::from_palette(Palette::SAAIO);
        let board = empty_board();
        let changed = HashMap::new();
        let sidebar = sidebar(&board, &theme, &changed);

        let open = sidebar.label(&flow(EventKind::MergeRequest { url: url() }));
        let merged = sidebar.label(&flow(EventKind::Merged {
            url: url(),
            into: None,
        }));

        assert_eq!(open.content, "PR #42");
        assert_eq!(merged.content, "merged");
        assert_eq!(merged.style, theme.state.done);
    }

    #[test]
    fn colors_only_the_current_step() {
        use crate::workflow::Phase;
        let events = [
            EventKind::Started {
                name: "shop".into(),
                request: "x".into(),
                mode: Mode::Auto,
                phases: None,
                kind: None,
                workflow: None,
                prompt: None,
                merges: true,
            },
            EventKind::Phase {
                phase: Phase::of("plan"),
            },
            EventKind::Phase {
                phase: Phase::of("implement"),
            },
        ]
        .map(|kind| Event::new(0, kind));
        let flow = crate::fold::fold(fixtures::flow_id("id"), &events, None, 0).unwrap();
        let theme = Theme::from_palette(Palette::SAAIO);
        let board = empty_board();
        let changed = HashMap::new();
        let sidebar = sidebar(&board, &theme, &changed);

        let styles: Vec<_> = sidebar.steps(&flow).iter().map(|span| span.style).collect();

        assert_eq!(
            styles,
            [
                theme.ui.text,
                theme.ui.text,
                theme.phase.positions[1],
                theme.ui.faint,
                theme.ui.faint,
                theme.ui.faint,
                theme.ui.faint,
            ],
            "plan done, its join reached, implement current, the rest open"
        );
    }

    #[test]
    fn draws_a_stale_step_done_but_faint_and_does_not_reach_it() {
        use crate::workflow::Phase;
        let phase = |name: &str| EventKind::Phase {
            phase: Phase::of(name),
        };
        let started = EventKind::Started {
            name: "shop".into(),
            request: "x".into(),
            mode: Mode::Auto,
            phases: None,
            kind: None,
            workflow: None,
            prompt: None,
            merges: true,
        };
        let events = [
            started,
            phase("plan"),
            phase("implement"),
            phase("review"),
            phase("implement"),
        ]
        .map(|kind| Event::new(0, kind));
        let flow = crate::fold::fold(fixtures::flow_id("id"), &events, None, 0).unwrap();
        let theme = Theme::from_palette(Palette::SAAIO);
        let board = empty_board();
        let changed = HashMap::new();
        let sidebar = sidebar(&board, &theme, &changed);

        let spans = sidebar.steps(&flow);
        let drawn: Vec<_> = spans
            .iter()
            .map(|span| (span.content.as_ref(), span.style))
            .collect();

        let glyphs = &theme.glyphs;
        assert_eq!(
            drawn[4..],
            [
                (glyphs.step_done, theme.ui.faint),
                (glyphs.step_join, theme.ui.faint),
                (glyphs.step_open, theme.ui.faint),
            ],
            "review stale, the join after implement not reached, MR open"
        );
        assert_eq!(drawn[3], (glyphs.step_join, theme.ui.faint));
    }

    #[test]
    fn a_note_is_what_the_flow_last_said_not_what_the_row_shows() {
        use crate::workflow::Phase;
        let flow = |kinds: Vec<EventKind>| {
            let mut events = vec![Event::new(
                0,
                EventKind::Started {
                    name: "shop".into(),
                    request: "x".into(),
                    mode: Mode::Auto,
                    phases: None,
                    kind: None,
                    workflow: None,
                    prompt: None,
                    merges: true,
                },
            )];
            events.extend(kinds.into_iter().map(|kind| Event::new(1, kind)));
            crate::fold::fold(fixtures::flow_id("id"), &events, None, 2).unwrap()
        };
        let phase = |phase| EventKind::Phase { phase };

        let ready = flow(vec![
            phase(Phase::of("plan")),
            EventKind::Idle {
                note: "The design is ready for review.".into(),
            },
        ]);
        let working = flow(vec![
            phase(Phase::of("plan")),
            phase(Phase::of("implement")),
        ]);
        let told = flow(vec![
            EventKind::Message {
                text: "Semicolons.".into(),
            },
            EventKind::Working,
            phase(Phase::of("implement")),
        ]);

        assert_eq!(
            last_note(&ready).as_deref(),
            Some("The design is ready for review.")
        );
        assert_eq!(last_note(&working), None);
        assert_eq!(last_note(&told).as_deref(), Some("master: Semicolons."));
        let answered = flow(vec![EventKind::waiting("Which?"), EventKind::Working]);
        assert_eq!(last_note(&answered), None, "not the old question");
    }
}
