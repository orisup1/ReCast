//! Startup banner: a neofetch-style rendering of the ReCast keycap logo shown
//! only when the program is launched directly from an interactive terminal.
//!
//! When ReCast is started by the macOS LaunchAgent or the Windows Scheduled
//! Task (its "app" autostart forms), its stdout is redirected to a log file or
//! not attached to any console — so `IsTerminal` is false and no banner prints.
//! A direct `recast` command in a shell has a TTY on stdout, so the user gets
//! greeted with the logo drawn to the left of a small info panel.
//!
//! The drawing is produced from an embedded 32×32 RGBA snapshot of the icon
//! (`assets/banner-logo.rgba`, regenerable from `assets/banner-logo.svg`) using
//! Unicode upper-half blocks (`▀`): each character packs two vertical pixels as
//! foreground (top) and background (bottom), so the 32×32 image draws in 32×16
//! cells at the icon's true aspect ratio. Color is emitted as 24-bit truecolor
//! when the terminal advertises it (`COLORTERM`) and quantized to xterm-256
//! otherwise — notably for stock macOS Terminal.app, which is not truecolor.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

/// Raw 32×32 RGBA of the upright keycap icon, baked in at compile time.
const LOGO_RGBA: &[u8] = include_bytes!("../assets/banner-logo.rgba");
pub(crate) const LOGO_W: usize = 32;
pub(crate) const LOGO_H: usize = 32;
/// Alpha at or above this counts as an opaque pixel.
const ALPHA_CUTOFF: u8 = 110;
const STOP_HELP: &str = if cfg!(target_os = "windows") {
    "Quit from the tray"
} else {
    "recast --stop"
};

/// True when stdout is connected to an interactive terminal, i.e. the program
/// was run by a direct shell command rather than an autostart service.
pub fn ran_from_terminal() -> bool {
    std::io::stdout().is_terminal()
}

/// Print the logo banner to stdout. Intended to be called only when
/// [`ran_from_terminal`] returns true. Honors `NO_COLOR` (https://no-color.org)
/// by falling back to a plain monochrome rendering (the half-block drawing needs
/// color to convey shape).
pub fn print_logo(animate: bool) {
    let mut out = std::io::stdout().lock();
    if std::env::var_os("NO_COLOR").is_some() {
        let _ = out.write_all(plain_banner().as_bytes());
        return;
    }
    let depth = color_depth();
    if animate && std::env::var("TERM").as_deref() != Ok("dumb") {
        let _ = animate_logo(&mut out, depth);
    }
    let _ = out.write_all(color_banner(depth).as_bytes());
}

pub(crate) const SWEEP: Duration = Duration::from_millis(720);

pub(crate) fn sweep_front(elapsed: Duration) -> f32 {
    elapsed.as_secs_f32() / SWEEP.as_secs_f32() * (LOGO_W + LOGO_H + 9) as f32
}

pub(crate) fn sweep_color((r, g, b): (u8, u8, u8), distance: f32) -> (u8, u8, u8) {
    let glow = (1.0 - distance.abs() / 9.0).max(0.0);
    let light = if distance > 0.0 {
        0.18 + 0.82 * glow
    } else {
        1.0
    };
    let channel = |v: u8| ((v as f32 + (255 - v) as f32 * glow) * light).round() as u8;
    (channel(r), channel(g), channel(b))
}

// Keep the cursor visible and the terminal in normal mode even if interrupted.
// Only rewind rows we just wrote. A resize can reflow them, so stop on resize.
fn animate_logo(out: &mut impl Write, depth: ColorDepth) -> std::io::Result<()> {
    let size = crossterm::terminal::size()?;
    let lines = LOGO_H / 2 + 1;
    if size.0 as usize <= LOGO_W + 2 || size.1 as usize <= lines {
        return Ok(());
    }
    let start = Instant::now();
    while start.elapsed() < SWEEP {
        let elapsed = start.elapsed();
        if crossterm::terminal::size()? != size {
            return Ok(());
        }
        let rows = logo_rows(depth, sweep_front(elapsed));
        write!(out, "\n  {}\n", rows.join("\n  "))?;
        out.flush()?;
        std::thread::sleep(
            (elapsed + Duration::from_millis(32))
                .min(SWEEP)
                .saturating_sub(start.elapsed()),
        );
        if crossterm::terminal::size()? != size {
            return Ok(());
        }
        write!(out, "\r\x1b[{lines}A")?;
    }
    Ok(())
}

/// Info lines shown to the right of the drawing (label, value), neofetch-style.
fn info_lines(cyan: &str, dim: &str, bold: &str, reset: &str) -> Vec<String> {
    let v = env!("CARGO_PKG_VERSION");
    vec![
        format!("{bold}{cyan}ReCast{reset} {dim}v{v}{reset}"),
        format!("{dim}──────────────────────────────{reset}"),
        format!("{cyan}Layouts{reset}   English ⇄ Hebrew"),
        format!("{cyan}Options{reset}   recast --help"),
        format!("{cyan}Stop{reset}      {STOP_HELP}"),
    ]
}

/// Terminal color capability. macOS Terminal.app (and some others) speak only
/// 256-color SGR, not 24-bit; emitting truecolor there renders wrong, so we
/// detect support and quantize down when it's absent.
#[derive(Clone, Copy)]
pub enum ColorDepth {
    True,
    Ansi256,
}

/// Assume truecolor only when the terminal advertises it via `COLORTERM`
/// (iTerm2, kitty, WezTerm, Alacritty, Ghostty, most modern Linux terminals).
/// Everything else — notably stock macOS Terminal.app — gets the 256-color path.
pub(crate) fn color_depth() -> ColorDepth {
    match std::env::var("COLORTERM") {
        Ok(v) if v.contains("truecolor") || v.contains("24bit") => ColorDepth::True,
        _ => ColorDepth::Ansi256,
    }
}

/// SGR foreground escape for the detected depth.
fn fg(depth: ColorDepth, r: u8, g: u8, b: u8) -> String {
    match depth {
        ColorDepth::True => format!("\x1b[38;2;{r};{g};{b}m"),
        ColorDepth::Ansi256 => format!("\x1b[38;5;{}m", rgb_to_256(r, g, b)),
    }
}

/// SGR background escape for the detected depth.
fn bg(depth: ColorDepth, r: u8, g: u8, b: u8) -> String {
    match depth {
        ColorDepth::True => format!("\x1b[48;2;{r};{g};{b}m"),
        ColorDepth::Ansi256 => format!("\x1b[48;5;{}m", rgb_to_256(r, g, b)),
    }
}

/// Map a 24-bit color to the nearest xterm-256 index, considering both the
/// 6×6×6 color cube and the grayscale ramp and picking whichever is closer.
pub(crate) fn rgb_to_256(r: u8, g: u8, b: u8) -> u8 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let nearest_level = |v: u8| -> usize {
        let mut best = 0usize;
        let mut bd = i32::MAX;
        for (i, &lv) in LEVELS.iter().enumerate() {
            let d = (lv - v as i32).abs();
            if d < bd {
                bd = d;
                best = i;
            }
        }
        best
    };
    let dist = |c: (i32, i32, i32)| {
        let (dr, dg, db) = (c.0 - r as i32, c.1 - g as i32, c.2 - b as i32);
        dr * dr + dg * dg + db * db
    };

    // Color-cube candidate.
    let (ri, gi, bi) = (nearest_level(r), nearest_level(g), nearest_level(b));
    let cube_code = 16 + 36 * ri + 6 * gi + bi;
    let cube_rgb = (LEVELS[ri], LEVELS[gi], LEVELS[bi]);

    // Grayscale-ramp candidate (indices 232..=255, values 8,18,…,238).
    let gray = (r as i32 + g as i32 + b as i32) / 3;
    let gray_i = ((gray - 3).max(0) / 10).min(23);
    let gray_val = 8 + 10 * gray_i;
    let gray_code = 232 + gray_i;

    if dist((gray_val, gray_val, gray_val)) < dist(cube_rgb) {
        gray_code as u8
    } else {
        cube_code as u8
    }
}

/// Compose the logo drawing beside the info panel.
fn color_banner(depth: ColorDepth) -> String {
    let cyan = "\x1b[38;5;39m";
    let dim = "\x1b[2m";
    let bold = "\x1b[1m";
    let reset = "\x1b[0m";

    let rows = logo_rows(depth, sweep_front(SWEEP));
    let info = info_lines(cyan, dim, bold, reset);
    // Vertically center the info panel against the drawing.
    let start = rows.len().saturating_sub(info.len()) / 2;

    let mut s = String::from("\n");
    for (i, row) in rows.iter().enumerate() {
        s.push_str("  ");
        s.push_str(row);
        if i >= start && i - start < info.len() {
            s.push_str("   ");
            s.push_str(&info[i - start]);
        }
        s.push('\n');
    }
    s.push('\n');
    s
}

pub(crate) fn logo_pixel(x: usize, y: usize) -> Option<(u8, u8, u8)> {
    let i = (y * LOGO_W + x) * 4;
    (LOGO_RGBA[i + 3] >= ALPHA_CUTOFF).then(|| (LOGO_RGBA[i], LOGO_RGBA[i + 1], LOGO_RGBA[i + 2]))
}

/// Render the embedded RGBA image as half-block rows. Each returned string is
/// exactly `LOGO_W` display cells wide (transparent pixels become spaces), so
/// callers can append text after it and keep alignment.
fn logo_rows(depth: ColorDepth, front: f32) -> Vec<String> {
    let mut rows = Vec::with_capacity(LOGO_H / 2);
    let mut y = 0;
    while y < LOGO_H {
        let mut s = String::new();
        for x in 0..LOGO_W {
            // `▀` shows the top pixel as foreground, the bottom as background;
            // `▄` is the inverse. When only one half is opaque we reset the
            // other to the terminal's default so transparency reads correctly.
            let pixel =
                |row| logo_pixel(x, row).map(|rgb| sweep_color(rgb, (x + row) as f32 - front));
            match (pixel(y), pixel(y + 1)) {
                (Some((tr, tg, tb)), Some((br, bgc, bb))) => {
                    s.push_str(&fg(depth, tr, tg, tb));
                    s.push_str(&bg(depth, br, bgc, bb));
                    s.push('▀');
                }
                (Some((tr, tg, tb)), None) => {
                    s.push_str("\x1b[0m");
                    s.push_str(&fg(depth, tr, tg, tb));
                    s.push('▀');
                }
                (None, Some((br, bgc, bb))) => {
                    s.push_str("\x1b[0m");
                    s.push_str(&fg(depth, br, bgc, bb));
                    s.push('▄');
                }
                (None, None) => s.push_str("\x1b[0m "),
            }
        }
        s.push_str("\x1b[0m");
        rows.push(s);
        y += 2;
    }
    rows
}

/// Monochrome fallback for `NO_COLOR`: a plain-ASCII keycap with the recast loop
/// and the same info, since the half-block drawing conveys nothing without color.
fn plain_banner() -> String {
    let v = env!("CARGO_PKG_VERSION");
    format!(
        "\n\
   ,----------.      ReCast v{v}\n\
   | ,------. |      ------------------------------\n\
   | |  /\\  | |      Layouts   English <-> Hebrew\n\
   | | /  \\ | |      Options   recast --help\n\
   | '------' |      Stop      {STOP_HELP}\n\
   '----------'\n\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_reaches_white_then_restores_the_original_color() {
        let blue = (70, 167, 240);
        assert_eq!(sweep_color(blue, 32.0), (13, 30, 43));
        assert_eq!(sweep_color(blue, 0.0), (255, 255, 255));
        assert_eq!(
            sweep_color(blue, (LOGO_W + LOGO_H) as f32 - sweep_front(SWEEP)),
            blue
        );
    }

    #[test]
    fn logo_rows_are_uniform_and_half_height() {
        assert_eq!(logo_rows(ColorDepth::True, 0.0).len(), LOGO_H / 2);
        assert_eq!(logo_rows(ColorDepth::Ansi256, 0.0).len(), LOGO_H / 2);
    }

    #[test]
    fn rgb_to_256_is_in_range_and_sane() {
        // Pure white / black / brand blue land on reasonable indices.
        assert_eq!(rgb_to_256(0, 0, 0), 16);
        assert_eq!(rgb_to_256(255, 255, 255), 231);
        assert_eq!(rgb_to_256(17, 17, 17), 233);
        assert_eq!(rgb_to_256(17, 17, 25), 233);
        let _ = rgb_to_256(70, 167, 240); // must not panic / overflow
    }

    #[test]
    fn print_logo_does_not_panic() {
        // Exercises the format + write path. In `cargo test` stdout is captured
        // (not a TTY), so this prints nothing visible.
        print_logo(false);
    }

    #[test]
    fn print_logo_respects_no_color() {
        std::env::set_var("NO_COLOR", "1");
        print_logo(false);
        std::env::remove_var("NO_COLOR");
        print_logo(false);
    }

    #[test]
    fn terminal_detection_returns_without_panic() {
        let _: bool = ran_from_terminal();
    }
}
