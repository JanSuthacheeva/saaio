//! The sidebar's context line and the rail's tile: how full a worker's context is

use ratatui::text::{Line, Span};

use super::{Sidebar, WIDTH};
use crate::view::{FlowView, Level};

/// Columns before the line: the row's blank lead under the digit and the glyph.
const LEAD: usize = 5;
/// Columns after the line: a blank, the percent right-aligned in four, a blank.
const TAIL: usize = 6;
/// Cells of the line itself.
const CELLS: usize = WIDTH - LEAD - TAIL;

impl Sidebar<'_> {
    /// The context line: as many of its cells filled as the context is full, in the level's style
    /// (a low one as a middle one, so the line always shows), the rest a faint rule, then the
    /// percent, which stands out once the level is high. None without a context use.
    pub(super) fn meter(&self, flow: &FlowView) -> Option<Line<'static>> {
        let theme = self.theme;
        let context = flow.context?;
        let level = context.level();
        let fill = match level {
            Level::Low => theme.level_style(Level::Mid),
            _ => theme.level_style(level),
        };
        let percent = match level {
            Level::Low | Level::Mid => theme.ui.faint,
            _ => theme.level_style(level),
        };
        let filled = filled(context.percent);
        Some(Line::from(vec![
            Span::raw(" ".repeat(LEAD)),
            Span::styled(theme.glyphs.meter.repeat(filled), fill),
            Span::styled(theme.glyphs.dash.repeat(CELLS - filled), theme.ui.rule),
            Span::styled(format!(" {:>3}% ", context.percent), percent),
        ]))
    }

    /// The rail's tile in its level's style; None without a context use.
    pub fn tile(&self, flow: &FlowView) -> Option<Span<'static>> {
        let level = flow.context?.level();
        Some(Span::styled(
            self.theme.glyphs.tile,
            self.theme.level_style(level),
        ))
    }
}

/// How many of the line's cells `percent` fills: rounded, at least one once anything is used and
/// all of them only when full.
fn filled(percent: u8) -> usize {
    let percent = usize::from(percent.min(100));
    let cells = (percent * CELLS + 50) / 100;
    match percent {
        0 => 0,
        100 => CELLS,
        _ => cells.clamp(1, CELLS - 1),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::config::prefix::Prefix;
    use crate::fixtures;
    use crate::proto::PaneKey;
    use crate::ui::fit;
    use crate::ui::theme::{Palette, Theme};
    use crate::view::{Board, ContextUse, VIEW_VERSION};

    fn drawn<T>(percent: Option<u8>, draw: impl Fn(&Sidebar, &FlowView, &Theme) -> T) -> T {
        let board = Board {
            version: VIEW_VERSION,
            now: 0,
            count: 0,
            needs_you: 0,
            flows: Vec::new(),
        };
        let theme = Theme::from_palette(Palette::SAAIO);
        let changed = HashMap::new();
        let sidebar = Sidebar {
            board: &board,
            panes: &[],
            focus: &PaneKey::Master,
            cursor: None,
            peek: &[],
            master: None,
            master_state: None,
            now: 0,
            spin: 0,
            changed: &changed,
            home: None,
            prefix: Prefix::default(),
            theme: &theme,
        };
        let mut flow = fixtures::flow("shop", Vec::new(), 0);
        flow.context = percent.map(|percent| ContextUse { percent, tokens: 0 });
        draw(&sidebar, &flow, &theme)
    }

    fn line(percent: u8) -> String {
        drawn(Some(percent), |sidebar, flow, _| {
            sidebar.meter(flow).unwrap().to_string()
        })
    }

    #[test]
    fn draws_the_context_use_as_a_line_across_the_row_with_its_percent() {
        assert_eq!(
            line(41),
            format!("     {}{}  41% ", "━".repeat(12), "─".repeat(17))
        );
        for percent in [0, 1, 41, 99, 100] {
            assert_eq!(fit::columns(&line(percent)), WIDTH, "{percent}");
        }
    }

    #[test]
    fn fills_no_cell_at_nothing_one_at_once_and_the_last_only_when_full() {
        let cells = |percent| line(percent).matches('━').count();

        assert_eq!(
            [0, 1, 2, 50, 98, 99, 100].map(cells),
            [0, 1, 1, 15, 28, 28, 29]
        );
        assert!(line(100).ends_with(" 100% "));
        assert!(line(7).ends_with("   7% "));
    }

    #[test]
    fn colors_the_line_and_the_percent_by_how_pressing_the_context_use_is() {
        let styles = |percent| {
            drawn(Some(percent), |sidebar, flow, _| {
                let line = sidebar.meter(flow).unwrap();
                (line.spans[1].style, line.spans[3].style)
            })
        };
        let theme = Theme::from_palette(Palette::SAAIO);

        assert_eq!(styles(10), (theme.state.done, theme.ui.faint));
        assert_eq!(styles(60), (theme.state.done, theme.ui.faint));
        assert_eq!(styles(84), (theme.state.waiting, theme.state.waiting));
        assert_eq!(styles(93), (theme.state.blocked, theme.state.blocked));
    }

    #[test]
    fn the_tile_takes_the_color_of_its_level_and_a_low_one_is_faint() {
        let tile = |percent| {
            drawn(Some(percent), |sidebar, flow, _| {
                sidebar.tile(flow).unwrap()
            })
        };
        let theme = Theme::from_palette(Palette::SAAIO);

        assert_eq!(tile(10).content, "■");
        assert_eq!(tile(10).style, theme.ui.faint);
        assert_eq!(tile(60).style, theme.state.done);
        assert_eq!(tile(84).style, theme.state.waiting);
        assert_eq!(tile(93).style, theme.state.blocked);
    }

    #[test]
    fn a_flow_whose_context_use_is_unknown_has_no_line_and_no_tile() {
        assert!(drawn(None, |sidebar, flow, _| sidebar
            .meter(flow)
            .is_none()));
        assert!(drawn(None, |sidebar, flow, _| sidebar.tile(flow).is_none()));
    }
}
