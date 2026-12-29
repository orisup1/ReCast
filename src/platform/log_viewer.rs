//! Read-only live log hosted by the tray loop, with native, scalable controls.

use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};

use super::desktop::{Element, Kind, Window as Form};
use crate::types::LiveLog;

pub struct Window {
    pub form: Form,
    last_text: String,
}

impl Window {
    pub fn new(
        target: &EventLoopWindowTarget<()>,
        proxy: EventLoopProxy<()>,
    ) -> Result<Self, String> {
        let form = Form::new(
            target,
            proxy,
            "ReCast live log",
            [760.0, 460.0],
            [600.0, 360.0],
        )?;
        let mut window = Self {
            form,
            last_text: String::new(),
        };
        window.render("", false)?;
        window.form.show();
        Ok(window)
    }

    pub fn focus(&self) {
        self.form.show();
    }

    pub fn update(&mut self, log: &LiveLog) -> Result<(), String> {
        // Collapse duplicate clicks. Never turn a double-click on Stop into
        // a new session that would erase the entries being inspected.
        if self.form.actions().contains(&3) {
            if log.active() {
                log.stop();
            } else {
                log.start();
            }
        }
        let active = log.active();
        self.form.window.set_title(if active {
            "ReCast live log — recording"
        } else {
            "ReCast live log — stopped"
        });
        let text = log.text();
        self.render(&text, active)?;
        if text != self.last_text {
            self.form.scroll_to_end(2, text.encode_utf16().count());
            self.last_text = text;
        }
        Ok(())
    }

    fn render(&mut self, text: &str, active: bool) -> Result<(), String> {
        let [width, height] = self.form.size();
        self.form.render(vec![
            Element::new(
                1,
                Kind::Label,
                if active {
                    "Recording corrections and undo text in memory. Closing stops and clears the log."
                } else {
                    "Stopped. Closing this window or starting a new log clears these entries."
                },
                [16.0, 12.0, width - 188.0, 44.0],
            ),
            Element::new(
                3,
                Kind::Button,
                if active { "Stop logging" } else { "Start new log" },
                [width - 158.0, 14.0, 142.0, 32.0],
            ),
            Element::new(
                2,
                Kind::Text("Live log entries"),
                text,
                [16.0, 60.0, width - 32.0, height - 76.0],
            ),
        ])
    }
}
