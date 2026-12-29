//! The terminal dashboard behind `-g` / `--gui`.
//!
//! Linux and Windows only — `main` gates the module itself, because on macOS
//! the event tap owns the main run loop and the menubar is the UI there. Every
//! item below used to repeat that gate as a `cfg(any(linux, macos, windows))`
//! attribute, which was true on all three and so decided nothing.

mod startup;

use crate::types::{AppControl, Correction, PauseAction};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::{
    cursor::Show,
    event::{DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::{Backend, CrosstermBackend},
    layout::{Alignment, Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs, Wrap},
    Frame, Terminal,
};

#[cfg(target_os = "linux")]
static STOP_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
extern "C" fn request_stop(_: nix::libc::c_int) {
    STOP_REQUESTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Uptime as something readable at a glance. A raw second count is the one
/// number here nobody can use: "Uptime: 419213 s" answers the question with
/// arithmetic homework.
fn uptime_human(secs: u64) -> String {
    let (days, hours, mins) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    match (days, hours) {
        (0, 0) => format!("{}m {}s", mins, secs % 60),
        (0, _) => format!("{hours}h {mins}m"),
        _ => format!("{days}d {hours}h {mins}m"),
    }
}

/// One line of the corrections log: when it happened, what it was, and whether
/// the user took it back.
fn correction_line(c: &Correction) -> String {
    format!(
        "[{}] {} → {} ({}){}",
        c.at.strftime("%H:%M:%S"),
        c.from,
        c.to,
        c.kind.tag(),
        if c.paused_word().is_some() {
            "  ↩ undone · paused"
        } else if c.undone {
            "  ↩ undone"
        } else {
            ""
        }
    )
}

pub fn run_tui(control: Arc<AppControl>) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use nix::sys::signal::{self, SaFlags, SigAction, SigHandler, SigSet, Signal};
        // Let --stop run terminal cleanup instead of leaving raw mode active.
        let action = SigAction::new(
            SigHandler::Handler(request_stop),
            SaFlags::SA_RESTART,
            SigSet::empty(),
        );
        unsafe { signal::sigaction(Signal::SIGTERM, &action)? };
    }
    // Setup terminal
    let mut stdout = io::stdout();
    enable_raw_mode()?;
    let res = (|| {
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let backend = CrosstermBackend::new(&mut stdout);
        let mut terminal = Terminal::new(backend)?;
        let app = App {
            pause: control.pause_action(),
            control,
            start: Instant::now(),
            tab: 0,
            row: 0,
            help_line: 0,
            selected: None,
            settings_error: None,
        };
        run_app(&mut terminal, app)
    })();

    // Attempt every cleanup step even when setup or another cleanup step fails.
    let raw = disable_raw_mode();
    let screen = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture, Show);
    res.and(raw).and(screen)
}

fn run_app<B: Backend<Error = io::Error>>(
    terminal: &mut Terminal<B>,
    mut app: App,
) -> std::io::Result<()> {
    let depth = crate::banner::color_depth();
    let mut intro = std::env::var_os("NO_COLOR").is_none();
    loop {
        #[cfg(target_os = "linux")]
        if STOP_REQUESTED.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        app.pause = app.control.pause_action();
        terminal.draw(|f| {
            intro = intro && startup::draw(f, app.start.elapsed(), depth);
            if !intro {
                ui(f, &mut app);
            }
        })?;
        let delay = if intro { 25 } else { 100 };
        if crossterm::event::poll(Duration::from_millis(delay))? {
            if let Some(key) = command_key(crossterm::event::read()?) {
                intro = false;
                match key {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc => break,
                    KeyCode::Left | KeyCode::Char('h') => {
                        if app.tab > 0 {
                            app.tab -= 1;
                        }
                    }
                    KeyCode::Right | KeyCode::Char('l') => {
                        if app.tab < 2 {
                            app.tab += 1;
                        }
                    }
                    KeyCode::Char(number @ '1'..='3') => app.tab = number as usize - '1' as usize,
                    KeyCode::Up if app.tab == 1 => app.row = app.row.saturating_sub(1),
                    KeyCode::Down if app.tab == 1 => app.row = app.row.saturating_add(1),
                    KeyCode::Char('u') if app.tab == 1 => {
                        if let Some(correction) = &app.selected {
                            if correction.paused_word().is_some() {
                                correction.resume_word();
                            }
                        }
                    }
                    KeyCode::Up if app.tab == 2 => app.help_line = app.help_line.saturating_sub(1),
                    KeyCode::Down if app.tab == 2 => {
                        app.help_line = app.help_line.saturating_add(1)
                    }
                    KeyCode::Home => {
                        app.row = 0;
                        app.help_line = 0;
                    }
                    // The one switch: layout, spelling and completion together.
                    KeyCode::Char('e') | KeyCode::Char(' ') => {
                        let enabled = !app.control.is_switched_on();
                        app.settings_error = app.control.set_enabled(enabled).err();
                    }
                    // Pause for a while, or end a pause already running.
                    KeyCode::Char('p') => app.pause.apply(&app.control),
                    KeyCode::Char('r') => {
                        app.settings_error = crate::complete::try_reload_user_files().err();
                    }
                    KeyCode::Char('b') => {
                        use crate::config::{Config, LanguagePreference};
                        let current = Config::global().language_preference;
                        let next = match current {
                            LanguagePreference::Balanced => LanguagePreference::English,
                            LanguagePreference::English => LanguagePreference::Hebrew,
                            LanguagePreference::Hebrew => LanguagePreference::Balanced,
                        };
                        app.settings_error =
                            crate::settings::set_live(&app.control, "prefer", next.value()).err();
                    }
                    KeyCode::F(1) | KeyCode::Char('?') => app.tab = 2,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn command_key(event: Event) -> Option<KeyCode> {
    // Releases must not execute a command twice; retain existing repeat behavior.
    match event {
        Event::Key(key)
            if key.kind != KeyEventKind::Release
                && (key.modifiers.is_empty()
                    || (key.modifiers == KeyModifiers::SHIFT
                        && key.code == KeyCode::Char('?'))) =>
        {
            Some(key.code)
        }
        _ => None,
    }
}

fn ui(f: &mut Frame, app: &mut App) {
    let uptime = app.start.elapsed().as_secs();
    let history = app.control.history();

    // Styles
    let title_style = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    let border_style = Style::default().fg(Color::Gray);
    let normal = Style::default();
    let enabled_col = Style::default().fg(Color::Green);
    let disabled_col = Style::default().fg(Color::Red);
    let highlight = Style::default().bg(Color::DarkGray).fg(Color::Yellow);

    // Give the text all available rows on small terminals. Even at 40×12
    // people can read their status, reach every tab and find the quit key.
    let compact = f.area().height < 19 || f.area().width < 74;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(
            [
                Constraint::Length(if compact { 0 } else { 3 }), // header
                Constraint::Min(0),                              // body
                Constraint::Length(if compact { 1 } else { 3 }), // footer
            ]
            .as_ref(),
        )
        .split(f.area());

    // Header
    let header = Paragraph::new(Span::styled(
        format!(
            "ReCast v{} — layout correction, autocorrect and completion",
            env!("CARGO_PKG_VERSION")
        ),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .style(border_style)
            .title(Span::styled("Status", title_style))
            .title_alignment(Alignment::Center),
    )
    .alignment(Alignment::Center);
    f.render_widget(header, chunks[0]);

    // Body: horizontal split
    let split = app.tab == 0 && chunks[1].width >= 78 && chunks[1].height >= 18;
    let body_chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(if split { 50 } else { 100 }),
            Constraint::Min(0),
        ])
        .split(chunks[1]);

    // Left: tabs
    let titles = ["1 Info", "2 History", "3 Help"];
    let tabs = Tabs::new(titles.iter().map(|t| Line::from(*t)))
        .select(app.tab)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .style(border_style)
                .title(Span::styled("Menu", title_style))
                .title_alignment(Alignment::Center),
        )
        .style(normal)
        .highlight_style(highlight);
    f.render_widget(
        tabs,
        Layout::default()
            .constraints([Constraint::Length(3)].as_ref())
            .split(body_chunks[0])[0],
    );

    // Tab content
    let tab_area = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0)].as_ref())
        .split(body_chunks[0]);
    if app.tab != 1 {
        app.selected = None;
    }
    match app.tab {
        0 => render_info(
            f,
            tab_area[1],
            app,
            uptime,
            &normal,
            &enabled_col,
            &disabled_col,
        ),
        1 => {
            app.row = app.row.min(history.len().saturating_sub(1));
            // Actions target the entry the terminal actually drew.
            app.selected = history.get(app.row).cloned();
            render_log(f, tab_area[1], &history, app.row, &normal);
        }
        2 => render_help(f, tab_area[1], &normal, &mut app.help_line),
        _ => {}
    }

    if split {
        let right = Layout::default()
            .constraints([Constraint::Min(6), Constraint::Length(6)])
            .split(body_chunks[1]);
        let shortcuts = crate::notify::typing_actions(&crate::config::Config::global());
        f.render_widget(
            Paragraph::new(shortcuts.join("\n"))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title("Typing shortcuts"),
                )
                .wrap(Wrap { trim: true }),
            right[0],
        );
        let recent = if history.is_empty() {
            "Your next correction will appear here.".to_owned()
        } else {
            history
                .iter()
                .take(3)
                .map(correction_line)
                .collect::<Vec<_>>()
                .join("\n")
        };
        f.render_widget(
            Paragraph::new(recent).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Recent corrections"),
            ),
            right[1],
        );
    }

    if compact {
        let controls = match app.tab {
            1 => "q quit   ↑↓ select   u resume",
            2 => "q quit   ↑↓ scroll   Home top",
            _ => "q quit   e toggle   p pause   3 help",
        };
        f.render_widget(
            Paragraph::new(controls).alignment(Alignment::Center),
            chunks[2],
        );
        return;
    }
    let footer = Paragraph::new(Span::styled(
        match app.tab {
            1 => "↑ ↓ choose   u resume paused word   Home latest   1–3 tabs   q quit",
            2 => "↑ ↓ scroll   Home top   1–3 tabs   q quit",
            _ => "1–3 tabs   e toggle   p pause/resume   b language   r reload   q quit",
        },
        Style::default().fg(Color::Gray),
    ))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .style(border_style)
            .title(Span::styled("Controls", title_style))
            .title_alignment(Alignment::Center),
    )
    .alignment(Alignment::Center);
    f.render_widget(footer, chunks[2]);
}

#[allow(clippy::too_many_arguments)]
fn render_info(
    f: &mut Frame,
    area: ratatui::layout::Rect,
    app: &App,
    uptime: u64,
    normal: &Style,
    enabled_col: &Style,
    disabled_col: &Style,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(
            "Information",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ))
        .title_alignment(Alignment::Center);
    let enabled = app.control.is_switched_on() && !app.pause.resumes();
    let state = match app.pause {
        PauseAction::Resume { minutes } => format!("[PAUSED {minutes} min]"),
        PauseAction::Pause if enabled => "[ON]".to_string(),
        PauseAction::Pause => "[OFF]".to_string(),
    };
    let mut text = vec![
        Line::from(vec![
            Span::styled("Enabled: ", *normal),
            Span::styled(state, if enabled { *enabled_col } else { *disabled_col }),
        ]),
        Line::from(vec![
            Span::from("Fixed words: "),
            Span::styled(app.control.fixed_count().to_string(), *normal),
        ]),
        // The undo tally sits next to the fixed one because the pair is the
        // reading: corrections that stick are invisible, so only the ratio
        // says whether the thresholds suit this user.
        Line::from(vec![
            Span::from("Taken back: "),
            Span::styled(app.control.undo_count().to_string(), *normal),
        ]),
        Line::from(vec![
            Span::from("Uptime: "),
            Span::styled(uptime_human(uptime), *normal),
        ]),
        Line::from(format!(
            "Language: {} (b to change)",
            crate::config::Config::global().language_preference.label()
        )),
    ];
    if let Some(error) = &app.settings_error {
        text.push(Line::from(Span::styled(
            error,
            Style::default().fg(Color::Red),
        )));
    }
    if let Some(hint) = app.control.tighten_hint() {
        text.push(Line::from(""));
        text.push(Line::from(Span::styled(
            hint,
            Style::default().fg(Color::Yellow),
        )));
    }
    text.push(Line::from(""));
    text.push(Line::from(
        "Space checks a word. Shift + Space keeps it once. Press 3 for your shortcuts.",
    ));
    let paragraph = Paragraph::new(text).block(block).wrap(Wrap { trim: true });
    f.render_widget(paragraph, area);
}

/// The corrections themselves, newest first. This used to be a heartbeat of
/// "enabled=ON, fixed=3" lines, which said that something had happened without
/// ever saying what — the one question a log of silent text replacement exists
/// to answer.
fn render_log(
    f: &mut Frame,
    area: ratatui::layout::Rect,
    history: &[Correction],
    row: usize,
    normal: &Style,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(
            "Corrections",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ))
        .title_alignment(Alignment::Center);
    let items: Vec<ListItem> = if history.is_empty() {
        vec![ListItem::new("No corrections yet.")]
    } else {
        history
            .iter()
            .map(|c| ListItem::new(correction_line(c)))
            .collect()
    };
    let list = List::new(items)
        .block(block)
        .style(*normal)
        .highlight_style(Style::default().bg(Color::DarkGray).fg(Color::Yellow))
        .highlight_symbol(">> ");
    let mut state = ListState::default();
    state.select((!history.is_empty()).then_some(row));
    f.render_stateful_widget(list, area, &mut state);
}

fn render_help(f: &mut Frame, area: ratatui::layout::Rect, normal: &Style, skip: &mut usize) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(
            "Help",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ))
        .title_alignment(Alignment::Center);
    let mut text = vec![Line::from("While typing")];
    text.extend(crate::notify::typing_actions(&crate::config::Config::global()).map(Line::from));
    text.extend([
        Line::from("Tap again to cycle choices. Enter or cursor movement ends undo."),
        Line::from("Verified fields preserve up to 32 following characters on undo."),
        Line::from(
            "Undo pauses a word for this session. Press 2, select it and press u to resume.",
        ),
        Line::from(""),
        Line::from("Dashboard controls"),
        Line::from("  1 / 2 / 3   overview, corrections, help"),
        Line::from("  ↑ / ↓       select a correction or scroll help"),
        Line::from("  Home        latest correction or top of help"),
        Line::from("  ← / h     : previous tab"),
        Line::from("  → / l     : next tab"),
        Line::from("  e / Space : turn correction on/off (remembered across restarts)"),
        Line::from("  p         : pause for 30 minutes, or resume"),
        Line::from("  r         : re-read abbrev.txt and ignore.txt now"),
        Line::from("  b         : cycle Balanced / Prefer English / Prefer Hebrew (saved)"),
        Line::from("  q / Esc   : quit"),
        Line::from("  F1 / ?    : show this help"),
        Line::from(""),
        Line::from("Your files (edits are picked up within ~2s, no restart):"),
        Line::from("  abbrev.txt : `btw = by the way`, one per line"),
        Line::from("  ignore.txt : skip spelling fixes for these words, one per line"),
    ]);
    *skip = (*skip).min(text.len().saturating_sub(1));
    text.drain(..*skip);
    let paragraph = Paragraph::new(text)
        .block(block)
        .wrap(Wrap { trim: true })
        .style(*normal);
    f.render_widget(paragraph, area);
}

struct App {
    control: Arc<AppControl>,
    pause: PauseAction,
    start: Instant,
    tab: usize,
    row: usize,
    help_line: usize,
    selected: Option<Correction>,
    settings_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_terminals_keep_tabs_status_and_exit_visible() {
        let control = Arc::new(AppControl::new_for_test());
        let mut app = App {
            pause: control.pause_action(),
            control,
            start: Instant::now(),
            tab: 0,
            row: 0,
            help_line: 0,
            selected: None,
            settings_error: None,
        };
        for (width, height) in [(40, 12), (80, 24), (120, 32)] {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            for (tab, expected) in ["Uptime", "Corrections", "Undo a change"]
                .iter()
                .enumerate()
            {
                app.tab = tab;
                terminal.draw(|frame| ui(frame, &mut app)).unwrap();
                let screen = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>();
                for text in ["3 Help", "q quit", expected] {
                    assert!(screen.contains(text), "{width}×{height} missing {text}");
                }
            }
        }
    }

    #[test]
    fn key_release_does_not_dispatch_another_command_and_repeat_is_preserved() {
        use crossterm::event::KeyEvent;

        for code in [
            KeyCode::Char('e'),
            KeyCode::Char(' '),
            KeyCode::Char('p'),
            KeyCode::Char('b'),
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Char('q'),
        ] {
            let commands: Vec<_> = [
                KeyEventKind::Press,
                KeyEventKind::Repeat,
                KeyEventKind::Release,
            ]
            .into_iter()
            .filter_map(|kind| {
                command_key(Event::Key(KeyEvent::new_with_kind(
                    code,
                    KeyModifiers::NONE,
                    kind,
                )))
            })
            .collect();
            assert_eq!(commands, [code, code]);
        }
        assert_eq!(command_key(Event::Resize(80, 24)), None);
    }

    #[test]
    fn dashboard_shortcuts_leave_modified_keys_alone() {
        use crossterm::event::KeyEvent;
        for (key, modifiers) in [
            (KeyCode::Char(' '), KeyModifiers::CONTROL),
            (KeyCode::Char(' '), KeyModifiers::SHIFT),
            (KeyCode::Char('e'), KeyModifiers::ALT),
            (KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
        ] {
            assert_eq!(command_key(Event::Key(KeyEvent::new(key, modifiers))), None);
        }
        let help = KeyCode::Char('?');
        assert_eq!(
            command_key(Event::Key(KeyEvent::new(help, KeyModifiers::SHIFT))),
            Some(help)
        );
    }

    #[test]
    fn uptime_reads_as_a_duration_rather_than_a_number() {
        assert_eq!(uptime_human(0), "0m 0s");
        assert_eq!(uptime_human(90), "1m 30s");
        assert_eq!(uptime_human(3600), "1h 0m");
        assert_eq!(uptime_human(90_061), "1d 1h 1m");
    }
}
