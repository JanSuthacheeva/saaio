//! `Rail`: the sidebar folded to a digit, a glyph and a context tile per session

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use crate::proto::PaneKey;
use crate::ui::layout::RAIL_WIDTH;
use crate::ui::sidebar::{self, Mark, Row, Sidebar, plain};

/// The sidebar folded to a digit and a glyph per session, and a tile for how full a worker's
/// context is, for more room in the pane.
#[derive(Debug)]
pub struct Rail<'a> {
    pub sidebar: Sidebar<'a>,
}

impl Rail<'_> {
    /// The pane a click on this row focuses.
    pub fn key_at(&self, row: u16, height: u16) -> Option<PaneKey> {
        self.rows(height).into_iter().nth(usize::from(row))?.key
    }

    fn rows(&self, height: u16) -> Vec<Row> {
        let sidebar = &self.sidebar;
        let theme = sidebar.theme;
        let width = RAIL_WIDTH as usize;
        let master = *sidebar.focus == PaneKey::Master;
        let digit = |focused: bool| {
            if focused {
                theme.ui.strong
            } else {
                theme.ui.faint
            }
        };
        let mark = |focused: bool| if focused { Mark::Focus } else { Mark::None };
        let mut rows = vec![
            plain(Line::from(vec![
                Span::raw(" "),
                Span::styled(theme.glyphs.mark, theme.ui.accent),
            ])),
            plain(Line::styled("─".repeat(width), theme.ui.rule)),
            Row {
                line: {
                    let mut spans =
                        vec![Span::styled(" 0 ", digit(master)), sidebar.master_glyph()];
                    if let Some(context) = sidebar.master_context {
                        spans.extend([Span::raw(" "), sidebar.tile(context)]);
                    }
                    Line::from(spans)
                },
                key: Some(PaneKey::Master),
                mark: mark(master),
            },
        ];
        let mut group = None;
        for (index, flow) in sidebar::workers(sidebar.board).into_iter().enumerate() {
            let heading = flow.group();
            if group != Some(heading) {
                group = Some(heading);
                rows.push(plain(Line::raw("")));
            }
            let key = PaneKey::Flow(flow.id);
            let focused = *sidebar.focus == key;
            let tone = theme.flow_style(flow);
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(sidebar::digit(index), digit(focused)),
                Span::raw(" "),
                Span::styled(sidebar.glyph(flow.state), tone),
            ];
            // How full its context is, in the rail's last column.
            if let Some(context) = flow.context {
                spans.extend([Span::raw(" "), sidebar.tile(context)]);
            }
            rows.push(Row {
                line: Line::from(spans),
                key: Some(key),
                mark: mark(focused),
            });
        }
        let room = usize::from(height.saturating_sub(2));
        rows.truncate(room);
        rows.resize_with(room, || plain(Line::raw("")));
        rows.push(plain(Line::styled("─".repeat(width), theme.ui.rule)));
        rows.push(plain(Line::styled(" C-␣", theme.ui.faint)));
        rows
    }
}

impl Widget for Rail<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        for (row, area) in self.rows(area.height).into_iter().zip(area.rows()) {
            row.render(area, buf, self.sidebar.theme);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::config::prefix::Prefix;
    use crate::fixtures;
    use crate::ui::fit;
    use crate::ui::theme::Theme;
    use crate::view::{Board, ContextUse, VIEW_VERSION, Workspace};

    fn worker(name: &str, percent: Option<u8>) -> crate::view::FlowView {
        let mut flow = fixtures::flow(name, Vec::new(), 0);
        flow.workspace = Some(Workspace {
            path: format!("/shop/{name}"),
            branch: None,
            slot: None,
            window: None,
            agent: "claude".into(),
            base: None,
        });
        flow.context = percent.map(|percent| ContextUse { percent, tokens: 0 });
        flow
    }

    #[test]
    fn the_master_and_workers_with_a_context_use_get_a_tile_in_the_last_column() {
        let flows = vec![worker("a", Some(93)), worker("b", None)];
        let board = Board {
            version: VIEW_VERSION,
            now: 0,
            count: flows.len(),
            needs_you: 0,
            flows,
        };
        let theme = Theme::default();
        let changed = HashMap::new();
        let rail = Rail {
            sidebar: Sidebar {
                board: &board,
                panes: &[],
                focus: &PaneKey::Master,
                cursor: None,
                peek: &[],
                master: None,
                master_state: None,
                master_context: Some(ContextUse {
                    percent: 62,
                    tokens: 0,
                }),
                now: 0,
                spin: 0,
                changed: &changed,
                home: None,
                prefix: Prefix::default(),
                theme: &theme,
            },
        };

        let rows = rail.rows(12);
        let of = |key: PaneKey| rows.iter().find(|row| row.key == Some(key)).unwrap();

        let master = &of(PaneKey::Master).line;
        assert!(master.to_string().ends_with(" ■"), "{master}");
        assert_eq!(fit::columns(&master.to_string()), usize::from(RAIL_WIDTH));
        assert_eq!(master.spans.last().unwrap().style, theme.state.waiting);

        let full = &of(PaneKey::Flow(fixtures::flow_id("a"))).line;
        assert!(full.to_string().ends_with(" ■"), "{full}");
        assert_eq!(fit::columns(&full.to_string()), usize::from(RAIL_WIDTH));
        assert_eq!(full.spans.last().unwrap().style, theme.state.blocked);
        assert!(
            !of(PaneKey::Flow(fixtures::flow_id("b")))
                .line
                .to_string()
                .contains('■')
        );
    }
}
