//! Modeless settings pages. All changes use the same validated, atomic saves as the tray.

use std::sync::Arc;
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
    shortcuts: Arc<Config>,
    applications: Vec<(String, String)>,
    selected_app: usize,
    message: String,
    example: usize,
    keyboard: usize,
    preview: crate::explain::LivePreview,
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
            shortcuts: Config::global(),
            applications: Vec::new(),
            selected_app: 0,
            message: "Changes save and apply immediately.".into(),
            example: 0,
            keyboard: 0,
            preview: Default::default(),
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
                    self.message = "Changes save and apply immediately.".into();
                    if self.page == 0 {
                        self.preview = Default::default();
                    } else if self.page == 2 {
                        self.refresh_apps(control, application);
                    }
                    break;
                }
                100 => control.set_enabled(self.form.checked(100)),
                101 | 102 | 107 | 112 | 208 => crate::settings::set_live(
                    control,
                    match action {
                        101 => "spell",
                        102 => "complete",
                        107 => "split",
                        112 => "phrase_completion",
                        _ => "smart_selection",
                    },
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
                    self.keyboard = usize::from(crate::explain::example_is_hebrew(self.example));
                    continue;
                }
                109 => {
                    self.keyboard = self.form.selection(109);
                    continue;
                }
                105 => {
                    commands.push(Action::OpenConfig);
                    continue;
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
                206 => self
                    .shortcuts
                    .instant_undo()
                    .ok_or_else(|| "Choose a free Ctrl key first.".to_string())
                    .and_then(|setup| crate::settings::enable_instant_undo(control, setup)),
                207 => crate::settings::swap_suggestion_keys(control, &self.shortcuts),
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
                401..=404 => {
                    commands.push(Action::Edit(
                        crate::complete::RuleKind::ALL[(action - 401) as usize],
                    ));
                    continue;
                }
                405 => crate::complete::try_reload_user_files(),
                _ => Ok(()),
            };
            self.message = match result {
                Err(error) => error,
                Ok(()) if action == 206 => {
                    "Instant undo is on. Tap your undo key once to restore a correction.".into()
                }
                Ok(()) if action == 207 => {
                    "Suggestion keys swapped. Swap again to switch back.".into()
                }
                Ok(()) if action == 405 => "Word lists reloaded.".into(),
                Ok(()) => "Saved. Changes are active now.".into(),
            };
        }
        self.render(control)?;
        Ok(commands)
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
                let proxy = self.proxy.clone();
                self.preview
                    .update(self.example, self.keyboard == 1, &config, move || {
                        let _ = proxy.send_event(());
                    });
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
                        [24.0, 624.0, 190.0, 32.0],
                    ),
                    E::new(
                        4,
                        K::Label,
                        "Config file edits require restarting ReCast.",
                        [236.0, 630.0, content - 212.0, 32.0],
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
                self.shortcuts = Arc::clone(&config);
                for (id, label, values, selected, y, x) in [
                    (
                        204,
                        "Undo only · single tap",
                        &crate::config::MODIFIER_SHORTCUTS[..3],
                        &config.undo_shortcut,
                        154.,
                        24.,
                    ),
                    (
                        201,
                        "Undo or convert · double tap",
                        crate::config::ACTION_SHORTCUTS,
                        &config.action_shortcut,
                        154.,
                        right,
                    ),
                    (
                        202,
                        "Completion · single tap",
                        crate::config::MODIFIER_SHORTCUTS,
                        &config.completion_shortcut,
                        430.,
                        24.,
                    ),
                    (
                        203,
                        "Spelling suggestions · single tap",
                        crate::config::MODIFIER_SHORTCUTS,
                        &config.correction_shortcut,
                        430.,
                        right,
                    ),
                ] {
                    let mut elements = choice(id, label, values, selected, y, column);
                    for e in &mut elements {
                        e.frame[0] = x;
                    }
                    scene.extend(elements);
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
                    let y = 136.0 + index as f64 * 76.0;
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
                            "Suggest your own phrases with the completion key.",
                        ][index],
                        [24.0, y + 34.0, content, 40.0],
                    ));
                }
                scene.push(E::new(
                    405,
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
                E::new(107, K::Check(config.split_enabled), crate::config::MERGED_WORDS_LABEL, [24.0, 304.0, column, 30.0]),
                E::new(112, K::Check(config.phrase_completion), crate::config::PHRASE_COMPLETION_LABEL, [right, 304.0, column, 30.0]).enabled(config.complete_enabled),
                E::new(34, K::Label, crate::config::MERGED_WORDS_HINT, [24.0, 336.0, content, 44.0]),
                E::new(31, K::Heading, "Live preview", [24.0, 384.0, content, 28.0]),
                E::new(110, K::Label, "Example word", [24.0, 424.0, column, 22.0]),
                E::new(108, K::Choice(crate::explain::EXAMPLES.iter().map(|example| example.label()).collect(), self.example), "Example word", [24.0, 448.0, column, 32.0]),
                E::new(111, K::Label, "Keyboard layout", [right, 424.0, column, 22.0]),
                E::new(109, K::Choice(vec!["English".into(), "Hebrew".into()], self.keyboard), "Preview keyboard layout", [right, 448.0, column, 32.0]),
                E::new(32, K::Text("Live preview result"), &self.preview.text, [24.0, 490.0, content, 68.0]),
                E::new(33, K::Label, "Examples use your correction settings without app rules, prior words or learning.", [24.0, 568.0, content, 42.0]),
            ]);
        } else if self.page == 1 {
            let setup = config.instant_undo();
            let browsing = if cfg!(target_os = "macos") {
                "Repeat to browse. Space or typing accepts the highlight. Escape dismisses it."
            } else {
                "Repeat to cycle through replacements, including your original word."
            };
            scene.extend([
                E::new(30, K::Heading, "Undo and layout", [24., 110., content, 30.]),
                E::new(
                    31,
                    K::Label,
                    config.undo_setup_hint(),
                    [24., 226., content, 44.],
                ),
                E::new(
                    206,
                    K::Button,
                    config.instant_undo_label(),
                    [24., 276., column, 32.],
                )
                .enabled(setup.is_some()),
                E::new(
                    208,
                    K::Check(config.smart_selection),
                    "Smart selection rescue",
                    [right, 276., column, 32.],
                ),
                E::new(
                    36,
                    K::Label,
                    config.selection_hint(),
                    [24., 320., content, 54.],
                ),
                E::new(32, K::Heading, "Suggestions", [24., 388., content, 30.]),
                E::new(33, K::Label, browsing, [24., 500., content, 40.]),
                E::new(
                    207,
                    K::Button,
                    "Swap suggestion keys",
                    [24., 544., column, 32.],
                )
                .enabled(config.completion_shortcut != config.correction_shortcut),
                E::new(
                    34,
                    K::Label,
                    "Tap a key on its own. Other shortcuts still work.",
                    [right, 542., column, 46.],
                ),
            ]);
        }
        scene.push(E::new(
            90,
            K::Label,
            &self.message,
            [150.0, 22.0, width - 174.0, 36.0],
        ));
        // Native controls follow creation order during keyboard navigation.
        scene.sort_by(|a, b| {
            a.frame[1]
                .total_cmp(&b.frame[1])
                .then_with(|| a.frame[0].total_cmp(&b.frame[0]))
        });
        self.form.render_scrolling(scene)
    }
}
