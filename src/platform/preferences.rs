//! Modeless settings pages. All changes use the same validated, atomic saves as the tray.

use std::sync::{mpsc, Arc};
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};

use super::desktop::{Element as E, Kind as K, Window as Form};
use crate::config::{AppMode, Config, LanguagePreference};
use crate::types::AppControl;

pub enum Action {
    OpenConfig,
    Edit(crate::complete::RuleKind),
}

pub struct Window {
    pub form: Form,
    page: usize,
    applications: Vec<(String, String)>,
    selected_app: usize,
    message: String,
    example: usize,
    keyboard: usize,
    preview: String,
    preview_config: Option<Arc<Config>>,
    pending: Option<mpsc::Receiver<String>>,
    proxy: EventLoopProxy<()>,
}

fn choice(
    id: u16,
    label: &str,
    values: &[(&str, &str)],
    selected: &str,
    y: f64,
    width: f64,
) -> Vec<E> {
    vec![
        E::new(id + 1000, K::Label, label, [24.0, y, width, 24.0]),
        E::new(
            id,
            K::Choice(
                values.iter().map(|(_, label)| (*label).into()).collect(),
                values
                    .iter()
                    .position(|(value, _)| *value == selected)
                    .unwrap_or(0),
            ),
            label,
            [24.0, y + 27.0, width, 32.0],
        ),
    ]
}

impl Window {
    pub fn new(
        target: &EventLoopWindowTarget<()>,
        proxy: EventLoopProxy<()>,
        control: &AppControl,
        application: Option<&(String, String)>,
    ) -> Result<Self, String> {
        let form = Form::new(
            target,
            proxy.clone(),
            "ReCast Settings",
            [740.0, 620.0],
            [660.0, 460.0],
        )?;
        let mut window = Self {
            form,
            page: 0,
            applications: Vec::new(),
            selected_app: 0,
            message: "Changes save and apply immediately.".into(),
            example: 0,
            keyboard: 0,
            preview: String::new(),
            preview_config: None,
            pending: None,
            proxy,
        };
        window.refresh_apps(control, application);
        window.render(control)?;
        window.form.show();
        Ok(window)
    }

    fn refresh_apps(&mut self, control: &AppControl, application: Option<&(String, String)>) {
        let mut apps = Vec::new();
        if let Some(app) = application {
            apps.push(app.clone());
        }
        let mut saved = crate::types::lock_forgiving(&control.excluded_apps).clone();
        saved.extend(
            crate::types::lock_forgiving(&control.layout_only_apps)
                .iter()
                .cloned(),
        );
        saved.extend(
            crate::types::lock_forgiving(&control.manual_only_apps)
                .iter()
                .cloned(),
        );
        saved.sort();
        saved.dedup();
        for id in saved {
            if !apps
                .iter()
                .any(|(_, known)| known.eq_ignore_ascii_case(&id))
            {
                apps.push((id.clone(), id));
            }
        }
        self.applications = apps;
        self.selected_app = 0;
    }

    pub fn update(
        &mut self,
        control: &AppControl,
        application: Option<&(String, String)>,
    ) -> Result<Vec<Action>, String> {
        let mut commands = Vec::new();
        for action in self.form.actions() {
            let result = match action {
                10..=13 => {
                    self.page = (action - 10) as usize;
                    self.preview_config = None;
                    self.message = "Changes save and apply immediately.".into();
                    if self.page == 2 {
                        self.refresh_apps(control, application);
                    }
                    break;
                }
                100 => control.set_enabled(self.form.checked(100)),
                101 | 102 => crate::settings::set_live(
                    control,
                    if action == 101 { "spell" } else { "complete" },
                    if self.form.checked(action) {
                        "true"
                    } else {
                        "false"
                    },
                ),
                103 => crate::settings::set_live(
                    control,
                    "spell_dist",
                    &self.form.selection(103).to_string(),
                ),
                104 => {
                    if crate::prefs::set_autostart(self.form.checked(104)) {
                        Ok(())
                    } else {
                        Err("Could not change Start at login. Your previous setting is still shown.".into())
                    }
                }
                108 => {
                    self.example = self.form.selection(108);
                    self.keyboard = usize::from(crate::explain::EXAMPLES.get(self.example)
                        .is_some_and(|word| word.chars().any(|c| ('א'..='ת').contains(&c))));
                    self.preview_config = None;
                    continue;
                }
                109 => {
                    self.keyboard = self.form.selection(109);
                    self.preview_config = None;
                    continue;
                }
                105 => {
                    commands.push(Action::OpenConfig);
                    Ok(())
                }
                106 => LanguagePreference::ALL
                    .get(self.form.selection(106))
                    .ok_or_else(|| "Choose a language preference.".to_string())
                    .and_then(|preference| {
                        crate::settings::set_live(control, "prefer", preference.value())
                    }),
                201..=204 => {
                    let (key, values) = match action {
                        201 => ("action_shortcut", crate::config::ACTION_SHORTCUTS),
                        202 => ("completion_shortcut", crate::config::MODIFIER_SHORTCUTS),
                        203 => ("correction_shortcut", crate::config::MODIFIER_SHORTCUTS),
                        _ => ("undo_shortcut", &crate::config::MODIFIER_SHORTCUTS[..3]),
                    };
                    values
                        .get(self.form.selection(action))
                        .ok_or_else(|| "Choose a shortcut.".to_string())
                        .and_then(|(value, _)| crate::settings::set_live(control, key, value))
                }
                206 => crate::config::Config::global().recommended_undo()
                    .ok_or_else(|| "No separate Ctrl key is available. Choose separate action and undo bindings first.".to_string())
                    .and_then(|key| crate::settings::set_live(control, "undo_shortcut", key)),
                301 => {
                    self.selected_app = self.form.selection(301);
                    // Render this application's mode before accepting another action.
                    break;
                }
                302 => {
                    if let (Some((_, id)), Some(mode)) = (
                        self.applications.get(self.selected_app),
                        AppMode::ALL.get(self.form.selection(302)),
                    ) {
                        crate::settings::set_app_mode(control, id, *mode)
                    } else {
                        Err(
                            "Switch to an application first, then choose Use last application."
                                .into(),
                        )
                    }
                }
                303 => {
                    self.refresh_apps(control, application);
                    break;
                }
                401..=403 => {
                    commands.push(Action::Edit(
                        crate::complete::RuleKind::ALL[(action - 401) as usize],
                    ));
                    Ok(())
                }
                404 => crate::complete::try_reload_user_files(),
                _ => Ok(()),
            };
            self.message = match result {
                Err(error) => error,
                Ok(()) if action == 404 => "Word lists reloaded.".into(),
                Ok(()) => "Saved. Changes are active now.".into(),
            };
        }
        self.render(control)?;
        Ok(commands)
    }

    // The keyboard listener shares the UI thread on macOS. Keep dictionary
    // searches off it. Dropping the old receiver discards late results.
    fn refresh_preview(&mut self, config: &Arc<Config>) {
        if !self
            .preview_config
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, config))
        {
            self.preview_config = Some(Arc::clone(config));
            let word = crate::explain::EXAMPLES
                .get(self.example)
                .copied()
                .unwrap_or("recieve");
            let layout = if self.keyboard == 0 {
                crate::types::Language::English
            } else {
                crate::types::Language::Hebrew
            };
            let proxy = self.proxy.clone();
            let (send, receive) = mpsc::channel();
            self.pending = Some(receive);
            self.preview = "Checking example…".into();
            std::thread::spawn(move || {
                let result = match crate::explain::preview(word, layout, None) {
                    Ok((after, reason, _)) if after == word => {
                        format!("Unchanged · \u{2068}{word}\u{2069}\n{reason}")
                    }
                    Ok((after, reason, _)) => {
                        format!("\u{2068}{word}\u{2069} becomes \u{2068}{after}\u{2069}\n{reason}")
                    }
                    Err(error) => error,
                };
                if send.send(result).is_ok() {
                    let _ = proxy.send_event(());
                }
            });
        }
        if let Some(receive) = &self.pending {
            match receive.try_recv() {
                Ok(result) => self.preview = result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.preview = "Preview unavailable.".into()
                }
            }
            self.pending = None;
        }
    }

    fn render(&mut self, control: &AppControl) -> Result<(), String> {
        let [width, _] = self.form.size();
        let column = (width - 72.0) / 2.0;
        let right = column + 48.0;
        let content = width - 48.0;
        let config = Config::global();
        let mut scene = vec![E::new(1, K::Heading, "Settings", [24.0, 18.0, 120.0, 30.0])];
        for (index, title) in ["General", "Shortcuts", "Applications", "Word rules"]
            .iter()
            .enumerate()
        {
            scene.push(E::new(
                10 + index as u16,
                #[cfg(target_os = "macos")]
                K::Tab(self.page == index),
                #[cfg(target_os = "windows")]
                K::Button,
                if cfg!(target_os = "windows") && self.page == index {
                    format!("✓ {title}")
                } else {
                    title.to_string()
                },
                [
                    24.0 + index as f64 * content / 4.0,
                    58.0,
                    content / 4.0 - 8.0,
                    34.0,
                ],
            ));
        }
        match self.page {
            0 => {
                self.refresh_preview(&config);
                scene.extend([
                    E::new(
                        100,
                        K::Check(control.is_switched_on()),
                        "Enable correction",
                        [24.0, 108.0, column, 30.0],
                    ),
                    E::new(
                        101,
                        K::Check(config.spell_enabled),
                        "Correct spelling in English and Hebrew",
                        [24.0, 144.0, column, 30.0],
                    ),
                    E::new(
                        102,
                        K::Check(config.complete_enabled),
                        "Word completion and abbreviations",
                        [right, 144.0, column, 30.0],
                    ),
                    E::new(
                        3,
                        K::Label,
                        "Language preference",
                        [24.0, 198.0, column, 24.0],
                    ),
                    E::new(
                        106,
                        K::Choice(
                            LanguagePreference::ALL
                                .iter()
                                .map(|preference| preference.label().into())
                                .collect(),
                            LanguagePreference::ALL
                                .iter()
                                .position(|preference| *preference == config.language_preference)
                                .unwrap_or(0),
                        ),
                        "Language preference",
                        [24.0, 222.0, column, 32.0],
                    ),
                    E::new(
                        5,
                        K::Label,
                        "Spelling sensitivity",
                        [right, 198.0, column, 24.0],
                    ),
                    E::new(
                        103,
                        K::Choice(
                            vec![
                                "No automatic spelling edits".into(),
                                "Conservative".into(),
                                "Balanced".into(),
                                "Flexible".into(),
                            ],
                            config.spell_max_dist.min(3) as usize,
                        ),
                        "Spelling sensitivity",
                        [right, 222.0, column, 32.0],
                    ),
                    E::new(
                        105,
                        K::Button,
                        "Advanced settings…",
                        [24.0, 550.0, 190.0, 32.0],
                    ),
                    E::new(
                        4,
                        K::Label,
                        "Config file edits require restarting ReCast.",
                        [236.0, 556.0, content - 212.0, 32.0],
                    ),
                ]);
                if let Some(enabled) = crate::prefs::autostart_enabled() {
                    scene.push(E::new(
                        104,
                        K::Check(enabled),
                        "Start at login",
                        [right, 108.0, column, 30.0],
                    ));
                }
            }
            1 => {
                for (id, label, values, selected, y) in [
                    (
                        204,
                        "Undo only (single tap)",
                        &crate::config::MODIFIER_SHORTCUTS[..3],
                        config.undo_shortcut.as_str(),
                        130.0,
                    ),
                    (
                        201,
                        "Undo or convert (double tap)",
                        crate::config::ACTION_SHORTCUTS,
                        config.action_shortcut.as_str(),
                        215.0,
                    ),
                    (
                        202,
                        "Complete a word (single tap)",
                        crate::config::MODIFIER_SHORTCUTS,
                        config.completion_shortcut.as_str(),
                        300.0,
                    ),
                    (
                        203,
                        "Spelling suggestions (single tap)",
                        crate::config::MODIFIER_SHORTCUTS,
                        config.correction_shortcut.as_str(),
                        385.0,
                    ),
                ] {
                    scene.extend(choice(id, label, values, selected, y, content));
                }
            }
            2 => {
                let app = self.applications.get(self.selected_app);
                scene.extend([
                    E::new(3, K::Label, "Application", [24.0, 136.0, content, 24.0]),
                    E::new(301, K::Choice(if self.applications.is_empty() { vec!["No application detected".into()] } else { self.applications.iter().map(|(name, _)| name.clone()).collect() }, self.selected_app), "Application", [24.0, 164.0, content, 32.0]).enabled(app.is_some()),
                    E::new(4, K::Label, app.map_or("Switch to an app, then return here.".into(), |(_, id)| format!("Identifier: {id}")), [24.0, 208.0, content, 44.0]),
                    E::new(5, K::Label, "Correction mode", [24.0, 266.0, content, 24.0]),
                    E::new(302, K::Choice(AppMode::ALL.iter().map(|m| m.label().into()).collect(), app.and_then(|(_, id)| control.app_mode(Some(id))).and_then(|mode| AppMode::ALL.iter().position(|m| *m == mode)).unwrap_or(0)), "Correction mode", [24.0, 294.0, content, 32.0]).enabled(app.is_some()),
                    E::new(6, K::Label, "Layout only skips spelling, abbreviations, and completion. Manual only waits for a shortcut. Off pauses all correction in this application.", [24.0, 342.0, content, 58.0]),
                    E::new(303, K::Button, "Use last application", [24.0, 418.0, 210.0, 32.0]),
                ]);
            }
            _ => {
                for (index, kind) in crate::complete::RuleKind::ALL.iter().enumerate() {
                    let y = 136.0 + index as f64 * 98.0;
                    scene.push(E::new(
                        401 + index as u16,
                        K::Button,
                        format!("{}…", kind.title()),
                        [24.0, y, 240.0, 32.0],
                    ));
                    scene.push(E::new(
                        20 + index as u16,
                        K::Label,
                        [
                            "Words ReCast should leave unchanged.",
                            "Previously saved exceptions. Undo does not add words.",
                            "Custom shortcuts and their expansions.",
                        ][index],
                        [24.0, y + 40.0, content, 44.0],
                    ));
                }
                scene.push(E::new(
                    404,
                    K::Button,
                    "Reload lists",
                    [24.0, 444.0, 150.0, 32.0],
                ));
            }
        }
        if self.page == 0 {
            let sensitivity = match (config.spell_enabled, config.spell_max_dist) {
                (false, _) | (_, 0) => {
                    "Automatic spelling corrections are off. You can still request suggestions."
                }
                (_, 1) => "Conservative fixes common typos with a single edit.",
                (_, 2) => {
                    "Balanced fixes everyday spelling mistakes. Short words have stricter limits."
                }
                _ => "Flexible catches more complex mistakes and may change unfamiliar words.",
            };
            scene.extend([
                E::new(30, K::Label, sensitivity, [24.0, 264.0, content, 40.0]),
                E::new(31, K::Heading, "Live preview", [24.0, 310.0, content, 28.0]),
                E::new(110, K::Label, "Example word", [24.0, 350.0, column, 22.0]),
                E::new(108, K::Choice(crate::explain::EXAMPLES.iter().map(|s| s.to_string()).collect(), self.example), "Example word", [24.0, 374.0, column, 32.0]),
                E::new(111, K::Label, "Keyboard layout", [right, 350.0, column, 22.0]),
                E::new(109, K::Choice(vec!["English".into(), "Hebrew".into()], self.keyboard), "Preview keyboard layout", [right, 374.0, column, 32.0]),
                E::new(32, K::Text, &self.preview, [24.0, 416.0, content, 68.0]),
                E::new(33, K::Label, "Examples use your correction settings without app rules, prior words or learning.", [24.0, 494.0, content, 42.0]),
            ]);
        } else if self.page == 1 {
            scene.push(E::new(
                30,
                K::Label,
                config.undo_setup_hint(),
                [24.0, 476.0, content, 90.0],
            ));
            if config.undo_shortcut == "none" {
                if let Some(key) = config.recommended_undo() {
                    scene.push(E::new(
                        206,
                        K::Button,
                        format!("Enable {} undo", crate::config::modifier_label(key)),
                        [24.0, 570.0, 260.0, 32.0],
                    ));
                }
            }
        }
        scene.push(E::new(
            90,
            K::Label,
            &self.message,
            [150.0, 22.0, width - 174.0, 36.0],
        ));
        self.form.render_scrolling(scene)
    }
}
