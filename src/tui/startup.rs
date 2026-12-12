//! Sweep a diagonal highlight across the same keycap used by the CLI banner.
use crate::banner::{logo_pixel, rgb_to_256, ColorDepth, LOGO_H, LOGO_W};
use ratatui::{style::Color, Frame};
use std::time::Duration;

const WIDTH: u16 = LOGO_W as u16;
const HEIGHT: u16 = LOGO_H as u16 / 2 + 2;
const NAME: &str = "R e C a s t";

const END: Duration = Duration::from_millis(1000);

fn shade((r, g, b): (u8, u8, u8), distance: f32, depth: ColorDepth) -> Color {
    let (r, g, b) = crate::banner::sweep_color((r, g, b), distance);
    match depth {
        ColorDepth::True => Color::Rgb(r, g, b),
        ColorDepth::Ansi256 => Color::Indexed(rgb_to_256(r, g, b)),
    }
}

/// Return false once the dashboard should take over, including after a resize.
pub(super) fn draw(frame: &mut Frame, elapsed: Duration, depth: ColorDepth) -> bool {
    let area = frame.size();
    if elapsed >= END || area.width < WIDTH || area.height < HEIGHT {
        return false;
    }
    let left = area.x + (area.width - WIDTH) / 2;
    let top = area.y + (area.height - HEIGHT) / 2;
    let front = crate::banner::sweep_front(elapsed);
    let buf = frame.buffer_mut();
    for y in (0..LOGO_H).step_by(2) {
        for x in 0..LOGO_W {
            let pixel =
                |row| logo_pixel(x, row).map(|rgb| shade(rgb, (x + row) as f32 - front, depth));
            let cell = buf.get_mut(left + x as u16, top + (y / 2) as u16);
            match (pixel(y), pixel(y + 1)) {
                (Some(a), Some(b)) => cell.set_char('▀').set_fg(a).set_bg(b),
                (Some(a), None) => cell.set_char('▀').set_fg(a),
                (None, Some(b)) => cell.set_char('▄').set_fg(b),
                _ => continue,
            };
        }
    }
    let offset = (WIDTH - NAME.len() as u16) / 2;
    for (i, ch) in NAME.chars().enumerate() {
        let x = offset + i as u16;
        let color = shade((145, 215, 255), (x + HEIGHT * 2) as f32 - front, depth);
        buf.get_mut(left + x, top + HEIGHT - 1)
            .set_char(ch)
            .set_fg(color);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn sweep_lights_the_logo_then_yields_to_the_dashboard() {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        let mut render = |elapsed| {
            let mut visible = false;
            terminal
                .draw(|f| visible = draw(f, elapsed, ColorDepth::True))
                .unwrap();
            (visible, terminal.backend().buffer().clone())
        };
        let (visible, start) = render(Duration::ZERO);
        assert!(visible);
        let (visible, lit) = render(crate::banner::SWEEP);
        assert!(visible);
        assert_ne!(start, lit);
        assert_eq!(lit.get(10, HEIGHT - 1).fg, Color::Rgb(145, 215, 255));
        assert!(!render(END).0);
    }

    #[test]
    fn undersized_terminals_skip_the_intro() {
        for (width, height) in [(WIDTH - 1, HEIGHT), (WIDTH, HEIGHT - 1)] {
            Terminal::new(TestBackend::new(width, height))
                .unwrap()
                .draw(|f| assert!(!draw(f, Duration::ZERO, ColorDepth::Ansi256)))
                .unwrap();
        }
    }
}
