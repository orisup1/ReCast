//! A single guided step at a time, using the real keyboard engine.

use std::sync::atomic::Ordering;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};

use crate::platform::desktop::{Element as E, Kind as K, Window as Form};
use crate::types::AppControl;

pub struct Window {
    pub form: Form,
    recovery: Option<super::Recovery>,
    setup: Option<crate::config::UndoSetup>,
    error: String,
}

impl Window {
    pub fn new(
        target: &EventLoopWindowTarget<()>,
        proxy: EventLoopProxy<()>,
        control: &AppControl,
    ) -> Result<Self, String> {
        let form = Form::new(
            target,
            proxy,
            "Practice ReCast",
            [700.0, 520.0],
            [660.0, 460.0],
        )?;
        let mut practice = Self {
            form,
            recovery: None,
            setup: None,
            error: String::new(),
        };
        super::opened(control);
        if let Err(error) = practice.update(control, &crate::platform::status(control)) {
            control.practice_open.store(false, Ordering::Relaxed);
            return Err(error);
        }
        practice.form.show();
        practice.focus();
        Ok(practice)
    }

    pub fn focus(&self) {
        self.form.focus(20);
    }

    /// Return true when the explicit Skip/Done button closes practice.
    pub fn update(&mut self, control: &AppControl, health: &str) -> Result<bool, String> {
        let mut refocus = false;
        for action in self.form.actions() {
            self.error.clear();
            match action {
                10 => {
                    control.practice_stage.store(0, Ordering::Relaxed);
                    self.form.clear_input(20);
                    refocus = true;
                }
                11 => return Ok(true),
                26 => {
                    if let Some(setup) = self.setup {
                        self.error = crate::settings::enable_instant_undo(control, setup)
                            .err()
                            .unwrap_or_default();
                        refocus = self.error.is_empty();
                    }
                }
                23 => {
                    let values = ["none", "left_ctrl", "right_ctrl"];
                    if let Some(value) = values.get(self.form.selection(23)) {
                        self.error = crate::settings::set_live(control, "undo_shortcut", value)
                            .err()
                            .unwrap_or_default();
                        refocus = self.error.is_empty();
                    }
                }
                22 if self.recovery.is_some() => {
                    self.error = self
                        .recovery
                        .take()
                        .unwrap()
                        .apply(control)
                        .err()
                        .unwrap_or_default();
                    refocus = self.error.is_empty();
                }
                #[cfg(target_os = "macos")]
                22 => {
                    self.error = crate::platform::macos::open_setup_settings()
                        .err()
                        .unwrap_or_default()
                }
                #[cfg(target_os = "windows")]
                22 => unsafe {
                    use winapi::um::{shellapi::ShellExecuteW, winuser::SW_SHOWNORMAL};
                    let url: Vec<u16> = "ms-settings:regionlanguage"
                        .encode_utf16()
                        .chain(Some(0))
                        .collect();
                    let result = ShellExecuteW(
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        url.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        SW_SHOWNORMAL,
                    ) as isize;
                    if result <= 32 {
                        return Err("Could not open Windows Language settings. Open Settings > Time & language > Language manually.".into());
                    }
                },
                _ => (),
            }
        }
        let [width, height] = self.form.size();
        let footer = (height - 56.).clamp(404., 442.);
        let content = width - 48.;
        let config = crate::config::Config::global();
        let lesson = super::step(control, &config);
        let done = control.practice_stage.load(Ordering::Relaxed) >= 3;
        let (english, hebrew) = crate::layout::enabled_languages();
        let ready = english && hebrew;
        self.recovery = ready.then_some(lesson.recovery).flatten();
        self.setup = config.instant_undo();
        let instruction = match (english, hebrew) {
            (true, true) => lesson.instruction.as_str(),
            (true, false) => "Add a Hebrew keyboard, then return here. English is ready.",
            (false, true) => "Add an English keyboard, then return here. Hebrew is ready.",
            _ => "Add English and Hebrew keyboards, then return here.",
        };
        let message = if !self.error.is_empty() {
            self.error.as_str()
        } else if !ready {
            "ReCast checks for both keyboards automatically."
        } else if !health.starts_with("Active") && !done {
            health
        } else {
            "Practice stays on this device. It doesn't train ReCast or count toward your corrections."
        };
        // Keep the same control IDs and kinds across steps, even when the
        // shortcut changes. Rebuilding the form would lose the text and caret.
        let scene = vec![
            E::new(
                1,
                K::Heading,
                if ready {
                    lesson.title
                } else {
                    "Set up your keyboards"
                },
                [24., 20., content, 30.],
            ),
            E::new(4, K::Label, instruction, [24., 62., content, 44.]),
            E::new(
                20,
                K::Input,
                "Practice typing field",
                [24., 112., content, 34.],
            )
            .enabled(ready && lesson.accepts_input),
            E::new(
                6,
                K::Label,
                if ready {
                    lesson.tip
                } else {
                    "Return here after adding both input languages."
                },
                [24., 158., content, 42.],
            ),
            E::new(24, K::Heading, "One-tap undo", [24., 218., content, 30.]),
            E::new(
                23,
                K::Choice(
                    vec![
                        "Disabled".into(),
                        "Tap Left Ctrl".into(),
                        "Tap Right Ctrl".into(),
                    ],
                    ["none", "left_ctrl", "right_ctrl"]
                        .iter()
                        .position(|v| *v == config.undo_shortcut)
                        .unwrap_or(0),
                ),
                "Undo-only shortcut",
                [24., 258., 214., 34.],
            ),
            E::new(
                25,
                K::Label,
                config.undo_setup_hint(),
                [258., 258., width - 282., 84.],
            ),
            E::new(
                26,
                K::Button,
                config.instant_undo_label(),
                [24., 302., 214., 32.],
            )
            .enabled(self.setup.is_some()),
            E::new(7, K::Label, message, [24., 346., content, footer - 352.]),
            E::new(10, K::Button, "Start over", [24., footer, 116., 32.]),
            E::new(
                22,
                K::Button,
                self.recovery
                    .map_or("Keyboard settings…", super::Recovery::label),
                [152., footer, 190., 32.],
            ),
            E::new(
                11,
                K::Button,
                if done { "Done" } else { "Skip practice" },
                [width - 154., footer, 130., 32.],
            ),
        ];
        self.form.render_scrolling(scene)?;
        if refocus {
            self.focus();
        }
        Ok(false)
    }
}
