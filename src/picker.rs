use anyhow::{Result, anyhow, bail};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::{Frame, Terminal};

use crate::ui::colors_enabled;
use crate::util::prettier_bytes_u64;

/// A single selectable entry, copied out of the command layer so the picker
/// does not depend on the download flow.
pub(crate) struct FileItem {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) len: u64,
}

/// Owns the raw-mode + alternate-screen terminal until dropped, then restores it.
struct PickerTerminal {
    terminal: Terminal<CrosstermBackend<std::io::Stdout>>,
    active: bool,
}

impl PickerTerminal {
    fn new() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = std::io::stdout();
        if let Err(error) = crossterm::execute!(stdout, EnterAlternateScreen, Hide) {
            let _ = disable_raw_mode();
            return Err(error.into());
        }
        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self {
                terminal,
                active: true,
            }),
            Err(error) => {
                let _ = crossterm::execute!(std::io::stdout(), LeaveAlternateScreen, Show);
                let _ = disable_raw_mode();
                Err(error.into())
            }
        }
    }

    fn restore(&mut self) {
        if self.active {
            let _ = disable_raw_mode();
            let _ = crossterm::execute!(self.terminal.backend_mut(), LeaveAlternateScreen, Show);
            self.active = false;
        }
    }
}

impl Drop for PickerTerminal {
    fn drop(&mut self) {
        self.restore();
    }
}

fn render_picker(
    frame: &mut Frame<'_>,
    items: &[FileItem],
    order: &[usize],
    state: &mut ListState,
    use_color: bool,
) {
    let dim = if use_color {
        Style::default().fg(Color::DarkGray)
    } else {
        Style::default().add_modifier(Modifier::DIM)
    };
    let highlight = if use_color {
        Style::default().bg(Color::Cyan).fg(Color::Black)
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    };

    let max_name = order
        .iter()
        .map(|&index| items[index].name.chars().count())
        .max()
        .unwrap_or(0);

    let area = frame.area();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(dim)
        .title(Line::from(format!(" Select a file ({}) ", order.len())));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let list_area = chunks[0];
    let footer_area = chunks[1];

    // Keep the highlighted row inside the visible window.
    let height = usize::from(list_area.height);
    let selected = state.selected().unwrap_or(0);
    let offset = state.offset();
    if selected < offset {
        *state.offset_mut() = selected;
    } else if selected >= offset.saturating_add(height) {
        *state.offset_mut() = selected.saturating_sub(height.saturating_sub(1));
    }

    let list_items: Vec<ListItem<'static>> = order
        .iter()
        .map(|&index| {
            let name = &items[index].name;
            let padding = max_name.saturating_sub(name.chars().count());
            ListItem::new(Line::from(vec![
                Span::raw(name.clone()),
                Span::raw(" ".repeat(padding + 2)),
                Span::styled(prettier_bytes_u64(items[index].len), dim),
            ]))
        })
        .collect();

    frame.render_stateful_widget(
        List::new(list_items).highlight_style(highlight),
        list_area,
        state,
    );

    frame.render_widget(
        Paragraph::new("↑/↓ or j/k move   Enter select   q/esc cancel").style(dim),
        footer_area,
    );
}

/// Render an interactive file picker and return the chosen item's original index.
///
/// The caller is responsible for the non-TTY guard; this function assumes a
/// real terminal and will error if one cannot be prepared.
pub(crate) fn select_file(items: &[FileItem]) -> Result<usize> {
    if items.is_empty() {
        bail!("There's no file that maps to index 0");
    }

    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&left, &right| {
        let a = items[left].path.to_lowercase();
        let b = items[right].path.to_lowercase();
        a.cmp(&b)
            .then_with(|| items[left].path.cmp(&items[right].path))
    });

    let use_color = colors_enabled();
    let mut picker = PickerTerminal::new()
        .map_err(|error| anyhow!("Could not start interactive selection mode: {error}"))?;
    let mut state = ListState::default().with_selected(Some(0));

    let selected = loop {
        picker
            .terminal
            .draw(|frame| render_picker(frame, items, &order, &mut state, use_color))?;

        match event::read() {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                let current = state.selected().unwrap_or(0);
                let last = order.len() - 1;
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        state.select(Some(current.saturating_sub(1)));
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        state.select(Some((current + 1).min(last)));
                    }
                    KeyCode::Home | KeyCode::Char('g') => state.select(Some(0)),
                    KeyCode::End | KeyCode::Char('G') => state.select(Some(last)),
                    KeyCode::PageUp => state.select(Some(current.saturating_sub(10))),
                    KeyCode::PageDown => state.select(Some((current + 10).min(last))),
                    KeyCode::Enter => break order[current],
                    KeyCode::Esc | KeyCode::Char('q') => bail!("selection cancelled"),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        bail!("selection cancelled")
                    }
                    _ => {}
                }
            }
            Ok(_) => {}
            Err(error) => {
                bail!("interactive selection failed: {error}");
            }
        }
    };

    picker.restore();
    Ok(selected)
}
