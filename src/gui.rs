use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use eframe::egui::RichText;

use crate::types::AppControl;

struct App {
    control: Arc<AppControl>,
    last_app: Option<(String, String)>,
    last_app_check: std::time::Instant,
    error: Option<String>,
    toggle_error: Option<String>,
    history_message: Option<Result<String, String>>,
    show_shortcuts: bool,
    rule_editor: Option<crate::complete::RuleEditor>,
    review: Option<crate::review::linux::Window>,
    show_log: bool,
    health: String,
    show_practice: bool,
    practice_text: String,
    settings_page: usize,
    example: usize,
    preview_hebrew: bool,
    preview: crate::explain::LivePreview,
    practice_focus: bool,
    practice_error: Option<String>,
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Counter + checkbox state come from another thread; repaint to keep
        // the displayed count in sync without driving CPU when idle.
        ctx.request_repaint_after(Duration::from_millis(250));
        if self.last_app_check.elapsed() >= Duration::from_secs(1) {
            if let Some(app) = crate::platform::active_application() {
                self.last_app = Some(app);
            }
            self.last_app_check = std::time::Instant::now();
            self.health = crate::platform::status(&self.control);
            self.control.live_log.observe_health(&self.health);
        }
        let mut close_practice = false;
        egui::Window::new("Practice ReCast")
            .open(&mut self.show_practice)
            .default_width(390.)
            .show(ctx, |ui| {
                let config = crate::config::Config::global();
                let step = crate::practice::step(&self.control, &config);
                let done = self.control.practice_stage.load(std::sync::atomic::Ordering::Relaxed) >= 3;
                ui.heading(step.title);
                ui.label(step.instruction);
                let supported = crate::layout::focus_supported();
                let interactive = supported && step.accepts_input;
                let field = ui.add(egui::TextEdit::singleline(&mut self.practice_text)
                    .desired_width(f32::INFINITY).hint_text("Practice here").interactive(interactive));
                if interactive && self.practice_focus {
                    field.request_focus();
                    self.practice_focus = false;
                }
                if !supported {
                    ui.label("Live practice needs application detection. Use a supported Hyprland, Sway or X11 session.");
                } else if let Some(action) = step.recovery {
                    if ui.button(action.label()).clicked() {
                        self.practice_error = action.apply(&self.control).err();
                        self.practice_focus = self.practice_error.is_none();
                    }
                } else {
                    ui.label(step.tip);
                }
                ui.separator();
                ui.label(config.undo_setup_hint());
                if let Some(setup) = config.instant_undo() {
                    if ui.button(config.instant_undo_label()).clicked() {
                        self.practice_error = crate::settings::enable_instant_undo(&self.control, setup).err();
                        self.practice_focus = self.practice_error.is_none();
                    }
                }
                if let Some(error) = &self.practice_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if !self.health.starts_with("Active") { ui.label(&self.health); }
                ui.small("Practice stays local and doesn't train ReCast or count toward your corrections.");
                ui.horizontal(|ui| {
                    if ui.button("Start over").clicked() {
                        self.practice_text.clear();
                        self.practice_error = None;
                        self.practice_focus = true;
                        crate::practice::opened(&self.control);
                    }
                    close_practice = ui.button(if done { "Done" } else { "Skip practice" }).clicked();
                });
            });
        self.show_practice &= !close_practice;
        self.control
            .practice_open
            .store(self.show_practice, std::sync::atomic::Ordering::Relaxed);

        egui::Window::new("Typing shortcuts")
            .open(&mut self.show_shortcuts)
            .show(ctx, |ui| {
                ui.label(crate::notify::shortcuts());
            });

        let was_showing_log = self.show_log;
        egui::Window::new("Live log")
            .open(&mut self.show_log)
            .default_size([720.0, 400.0])
            .show(ctx, |ui| {
                if self.control.live_log.active() {
                    if ui.button("Stop logging").clicked() {
                        self.control.live_log.stop();
                    }
                } else if ui.button("Start new log").clicked() {
                    self.control.live_log.start();
                    self.control.live_log.observe_health(&self.health);
                }
                ui.small("Correction and undo text stays in memory. Closing this window stops logging. Closing or starting a new log clears the entries.");
                egui::ScrollArea::both().stick_to_bottom(true).show(ui, |ui| {
                    ui.monospace(self.control.live_log.text());
                });
            });
        if was_showing_log && !self.show_log {
            self.control.live_log.close();
        }

        if let Some(window) = &mut self.review {
            if !window.show(ctx, &self.control) {
                self.review = None;
            }
        }

        if let Some(editor) = &mut self.rule_editor {
            let mut open = true;
            let mut done = false;
            let page = editor.title();
            let field = egui::Id::new("word_rules_text");
            egui::Window::new(page)
                .open(&mut open)
                .default_size([600.0, 420.0])
                .show(ctx, |ui| {
                    ui.label(editor.hint());
                    ui.label("Correction pauses while this editor is open.");
                    egui::ScrollArea::vertical()
                        .max_height(280.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut editor.text)
                                    .id(field)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(12),
                            );
                        });
                    if let Some(error) = &self.error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    ui.horizontal(|ui| {
                        for (index, label) in editor.buttons().iter().enumerate() {
                            if ui.button(*label).clicked() {
                                match editor.act(index) {
                                    Ok(close) => {
                                        done = close;
                                        self.error = None;
                                    }
                                    Err(error) => self.error = Some(error),
                                }
                                break;
                            }
                        }
                    });
                });
            if !open {
                done = editor.act(1).unwrap_or(true);
                self.error = None;
            }
            if done || page != editor.title() {
                // Never restore a sample from Undo in another page or session.
                egui::TextEdit::store_state(ctx, field, Default::default());
            }
            if done {
                self.rule_editor = None;
                self.preview = Default::default();
                self.error = None;
                self.control.set_word_rules_open(false);
            }
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(8.0);
                ui.heading(
                    RichText::new("ReCast")
                        .size(24.0)
                        .strong()
                        .color(ui.visuals().text_color()),
                );
                ui.add_space(12.0);
                let (state, detail) = self.health.split_once(" — ").unwrap_or((&self.health, ""));
                ui.heading(state);
                ui.label(detail);

                if let Some((name, id)) = &self.last_app {
                    ui.label(format!("Correction in {name}"));
                    ui.horizontal_wrapped(|ui| {
                        for mode in crate::config::AppMode::ALL {
                            if ui.selectable_label(self.control.app_mode(Some(id)) == Some(mode), mode.label()).clicked() {
                                self.error = crate::settings::set_app_mode(&self.control, id, mode).err();
                            }
                        }
                    });
                }

                // Keep the saved switch distinct from the temporary pause.
                let mut enabled = self.control.is_switched_on();
                let checkbox = egui::Checkbox::new(
                    &mut enabled,
                    egui::RichText::new("Enable correction").color(ui.visuals().text_color()),
                );
                let response = ui.add(checkbox);
                if response.changed() {
                    self.toggle_error = self.control.set_enabled(enabled).err();
                }
                response.on_hover_ui(|ui| {
                    ui.label("Layout switching, spelling and completion — the one switch for all three");
                });
                ui.small("Turning this off keeps correction disabled after restarting ReCast.");
                if let Some(error) = &self.toggle_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }

                ui.group(|ui| {
                ui.label("Pause correction");
                ui.add_enabled_ui(enabled, |ui| {
                let pause = self.control.pause_action();
                // Expiry between pointer down and up changes the action.
                ui.push_id(("timed-pause", pause.resumes()), |ui| {
                    if ui.button(pause.label()).clicked() {
                        pause.apply(&self.control);
                    }
                });

                if let Some(id) = self.control.paused_app() {
                    if ui.button(format!("Resume in {id}")).clicked() {
                        self.control.resume_app();
                    }
                } else if let Some((name, id)) = &self.last_app {
                    if ui.button(format!("Pause in {name} until I switch away")).clicked() {
                        self.control.pause_in_app(id);
                    }
                } else {
                    ui.add_enabled(false, egui::Button::new("Pause in application (waiting for focus)"));
                }
                });
                });

                ui.add_space(12.0);
                ui.label(
                    RichText::new(format!("Words fixed: {}", self.control.fixed_count()))
                        .size(14.0)
                        .color(ui.visuals().text_color()),
                );
                // Shown next to the fixed count, and only once there is
                // something to show: the pair is what says whether the speller
                // is set where this user wants it.
                let undone = self.control.undo_count();
                if undone > 0 {
                    ui.label(
                        RichText::new(format!("Taken back: {undone}"))
                            .size(14.0)
                            .color(egui::Color32::GRAY),
                    );
                }
                if let Some(hint) = self.control.tighten_hint() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(hint)
                            .small()
                            .color(egui::Color32::from_rgb(220, 190, 90)),
                    );
                }
                ui.separator();
                if ui.add_enabled(self.review.is_none(), egui::Button::new("Review draft…")).clicked() {
                    self.review = Some(Default::default());
                    self.control.set_draft_editing(true);
                }
                let history = self.control.history();
                egui::CollapsingHeader::new(format!("Recent corrections ({})", history.len())).id_source("recent_corrections").show(ui, |ui| {
                    ui.label("Expand a correction to inspect why it changed.");
                    ui.small(format!("Undo while typing: {}. Ignore this word skips future spelling fixes. Keyboard layout corrections can still apply.", crate::config::Config::global().undo_gesture()));
                    if let Some(message) = &self.history_message {
                        match message {
                            Ok(text) => ui.label(text),
                            Err(error) => ui.colored_label(ui.visuals().error_fg_color, error),
                        };
                    }
                    if history.is_empty() {
                        ui.label("No corrections yet.");
                    }
                    for correction in history {
                        let ignore_status = correction.ignore_status();
                        let ignored = ignore_status.is_some_and(|(_, ignored)| ignored);
                        let label = format!("\u{2068}{}\u{2069} → \u{2068}{}\u{2069} · {} · {}{}", correction.from, correction.to, correction.at.strftime("%H:%M:%S"), if correction.undone { "Undone" } else { "Applied" }, if ignored { " · ignored" } else { "" });
                        ui.push_id(&correction.at, |ui| { egui::CollapsingHeader::new(label).id_source("entry").show(ui, |ui| {
                            for (label, word) in [("Original", &correction.from), ("Replacement", &correction.to)] {
                                ui.label(label);
                                let rtl = word.chars().find(|c| c.is_alphabetic()).is_some_and(|c| ('א'..='ת').contains(&c));
                                ui.with_layout(if rtl { egui::Layout::right_to_left(egui::Align::Center) } else { egui::Layout::left_to_right(egui::Align::Center) }, |ui| { ui.label(word); });
                            }
                            ui.label(correction.inspection());
                            if correction.paused_word().is_some() {
                                ui.label("Undo paused this word for the session.");
                                if ui.button("Resume word").clicked() {
                                    self.history_message = Some(Ok(correction.resume_word()));
                                    self.preview = Default::default();
                                }
                            }
                            if let Some((word, ignored)) = ignore_status {
                                if ui.button(if ignored { "Allow again" } else { "Ignore this word" }).on_hover_text(if ignored { "Remove this ignored word. Separate learned exceptions still apply." } else { "Skip future spelling fixes for this word. You can allow it again here." }).clicked() {
                                    self.history_message = crate::complete::set_word_ignored(word, !ignored).err().map(Err);
                                    self.preview = Default::default();
                                }
                                if ignored { ui.small("Ignored for spelling fixes. Allow again removes it from ignored words."); }
                            }
                        }); });
                    }
                });
                ui.separator();
                ui.heading("Settings");
                let previous_page = self.settings_page;
                ui.horizontal_wrapped(|ui| {
                    for (page, title) in ["General", "Shortcuts", "Applications", "Word rules"].iter().enumerate() {
                        ui.selectable_value(&mut self.settings_page, page, *title);
                    }
                });
                if previous_page != self.settings_page && self.settings_page == 0 {
                    self.preview = Default::default();
                }
                if self.settings_page == 3 { ui.group(|ui| {
                    for kind in crate::complete::RuleKind::ALL {
                        if ui.add_enabled(self.rule_editor.is_none(), egui::Button::new(kind.title())).clicked() {
                            match crate::complete::RuleEditor::open(kind) {
                                Ok(editor) => {
                                    self.rule_editor = Some(editor);
                                    self.error = None;
                                    self.control.set_word_rules_open(true);
                                }
                                Err(error) => self.error = Some(error),
                            }
                        }
                    }
                });
                }
                let cfg = crate::config::Config::global();
                if self.settings_page == 0 {
                ui.label("Language preference");
                let mut preference = cfg.language_preference;
                egui::ComboBox::from_id_source("prefer").selected_text(preference.label()).show_ui(ui, |ui| {
                    for value in crate::config::LanguagePreference::ALL {
                        ui.selectable_value(&mut preference, value, value.label());
                    }
                });
                ui.small("Switching away from your preferred language requires stronger evidence.");
                if preference != cfg.language_preference {
                    self.error = crate::settings::set_live(&self.control, "prefer", preference.value()).err();
                }
                for (label, key, mut checked) in [
                    ("Correct English/Hebrew spelling", "spell", cfg.spell_enabled),
                    ("Word completion and abbreviations", "complete", cfg.complete_enabled),
                    (crate::config::PHRASE_COMPLETION_LABEL, "phrase_completion", cfg.phrase_completion),
                    (crate::config::MERGED_WORDS_LABEL, "split", cfg.split_enabled),
                ] {
                    if ui.add_enabled(key != "phrase_completion" || cfg.complete_enabled, egui::Checkbox::new(&mut checked, label)).changed() {
                        let value = if checked { "true" } else { "false" };
                        self.error = crate::settings::set_live(&self.control, key, value).err();
                    }
                }
                ui.small(crate::config::MERGED_WORDS_HINT);
                let mut sensitivity = cfg.spell_max_dist.min(3) as usize;
                let labels = ["No automatic spelling edits", "Conservative — common typos only", "Balanced — everyday spelling mistakes", "Flexible — more complex typos"];
                egui::ComboBox::from_id_source("sensitivity").selected_text(labels[sensitivity]).show_ui(ui, |ui| {
                    for (index, label) in labels.iter().enumerate() { ui.selectable_value(&mut sensitivity, index, *label); }
                });
                if sensitivity != cfg.spell_max_dist as usize { self.error = crate::settings::set_live(&self.control, "spell_dist", &sensitivity.to_string()).err(); }
                ui.small("Flexible may change unfamiliar words. Short words keep stricter limits.");
                ui.separator();
                ui.strong("Live preview");
                let previous = self.example;
                egui::ComboBox::from_id_source("example").selected_text(crate::explain::EXAMPLES[self.example].label()).show_ui(ui, |ui| {
                    for (index, word) in crate::explain::EXAMPLES.iter().enumerate() { ui.selectable_value(&mut self.example, index, word.label()); }
                });
                if previous != self.example {
                    self.preview_hebrew = crate::explain::example_is_hebrew(self.example);
                }
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.preview_hebrew, false, "English keyboard");
                    ui.selectable_value(&mut self.preview_hebrew, true, "Hebrew keyboard");
                });
                let repaint = ctx.clone();
                self.preview.update(self.example, self.preview_hebrew, &crate::config::Config::global(), move || repaint.request_repaint());
                ui.label(&self.preview.text);
                ui.small("Uses current settings without prior words, app rules or learning.");
                }
                if self.settings_page == 1 {
                for (label, key, current, choices) in [
                    ("Double-tap action (undo / convert)", "action_shortcut", &cfg.action_shortcut, crate::config::ACTION_SHORTCUTS),
                    ("Completion (single tap)", "completion_shortcut", &cfg.completion_shortcut, crate::config::MODIFIER_SHORTCUTS),
                    ("Spelling suggestions (single tap)", "correction_shortcut", &cfg.correction_shortcut, crate::config::MODIFIER_SHORTCUTS),
                ] {
                    let mut selected = current.clone();
                    egui::ComboBox::from_id_source(key).selected_text(crate::config::modifier_label(&selected)).show_ui(ui, |ui| {
                        for &(value, text) in choices {
                            ui.selectable_value(&mut selected, value.into(), text);
                        }
                    });
                    ui.label(label);
                    if &selected != current {
                        self.error = crate::settings::set_live(&self.control, key, &selected).err();
                    }
                }
                ui.label("Undo only (single tap):");
                let mut shortcut = cfg.undo_shortcut.clone();
                egui::ComboBox::from_id_source("undo_shortcut").selected_text(crate::practice::shortcut_label(&shortcut)).show_ui(ui, |ui| {
                    for value in ["none", "left_ctrl", "right_ctrl"] {
                        ui.selectable_value(&mut shortcut, value.into(), crate::practice::shortcut_label(value));
                    }
                });
                if shortcut != cfg.undo_shortcut {
                    self.error = crate::settings::set_live(&self.control, "undo_shortcut", &shortcut).err();
                }
                ui.separator();
                ui.small(cfg.undo_setup_hint());
                if let Some(setup) = cfg.instant_undo() {
                    if ui.button(cfg.instant_undo_label()).clicked() {
                        self.error = crate::settings::enable_instant_undo(&self.control, setup).err();
                    }
                }
                if ui.add_enabled(cfg.completion_shortcut != cfg.correction_shortcut, egui::Button::new("Swap suggestion keys")).clicked() {
                    self.error = crate::settings::swap_suggestion_keys(&self.control, &cfg).err();
                }
                ui.separator();
                ui.strong("Selected text");
                let mut smart = cfg.smart_selection;
                if ui.checkbox(&mut smart, "Smart selection rescue").changed() {
                    self.error = crate::settings::set_live(&self.control, "smart_selection", if smart { "true" } else { "false" }).err();
                }
                ui.small(cfg.selection_hint());
                }
                if self.settings_page == 2 {
                ui.heading("Application modes");
                let mut excluded = crate::types::lock_forgiving(&self.control.excluded_apps).clone();
                excluded.extend(crate::types::lock_forgiving(&self.control.layout_only_apps).iter().cloned());
                excluded.extend(crate::types::lock_forgiving(&self.control.manual_only_apps).iter().cloned());
                excluded.sort(); excluded.dedup();
                if !crate::layout::focus_supported() {
                    ui.label("Application detection is unavailable. Saved restrictions pause correction when the app is unknown. Restore Full below to remove a restriction.");
                } else if let Some((name, id)) = &self.last_app {
                    ui.label(name).on_hover_text(id);
                    for mode in crate::config::AppMode::ALL {
                        if ui.selectable_label(self.control.app_mode(Some(id)) == Some(mode), mode.label()).clicked() {
                            self.error = crate::settings::set_app_mode(&self.control, id, mode).err();
                        }
                    }
                } else {
                    ui.label("Switch to the app you want to configure, then return here.");
                }
                for id in excluded {
                    if ui.button(format!("{id}: {} — restore Full", self.control.app_mode(Some(&id)).unwrap().label())).clicked() {
                        self.error = crate::settings::set_app_mode(&self.control, &id, crate::config::AppMode::Full).err();
                    }
                }
                }
                ui.label("Changes are saved and applied immediately.");
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if ui.button("Typing shortcuts…").clicked() {
                    self.show_shortcuts = true;
                }
                if ui.button("Live log…").clicked() {
                    self.show_log = true;
                }
                if ui.button("Practice correction and undo…").clicked() {
                    self.show_practice = true;
                    self.practice_focus = true;
                    self.practice_error = None;
                    self.practice_text.clear();
                    crate::practice::opened(&self.control);
                }
                ui.add_space(16.0);
                // `--window` runs ReCast in the foreground with the listener on
                // a background thread, so closing this window ends the process.
                // The label used to claim the opposite, which is the worst way
                // to find out: you close it and corrections stop.
                ui.label(
                    RichText::new("Closing this window quits ReCast.\nRun `make service` to keep it running at login.")
                        .small()
                        .italics()
                        .color(ui.visuals().text_color()),
                );
            });
            });
        });
    }
}

pub fn run(control: Arc<AppControl>) -> Result<(), eframe::Error> {
    // Load the same icon as used for the tray (32x32 RGBA)
    const ICON_RGBA: &[u8] = include_bytes!("../assets/tray-icon.rgba");
    let icon_data = egui::IconData {
        rgba: ICON_RGBA.to_vec(),
        width: 32,
        height: 32,
    };

    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([430.0, 560.0])
            .with_resizable(true)
            .with_icon(icon_data),
        ..Default::default()
    };
    eframe::run_native(
        "ReCast",
        opts,
        Box::new(|_cc| {
            Ok(Box::new(App {
                control,
                last_app: None,
                last_app_check: std::time::Instant::now(),
                error: None,
                toggle_error: None,
                history_message: None,
                show_shortcuts: false,
                rule_editor: None,
                review: None,
                show_log: false,
                health: "Starting…".into(),
                show_practice: false,
                practice_text: String::new(),
                settings_page: 0,
                example: 0,
                preview_hebrew: false,
                preview: Default::default(),
                practice_focus: false,
                practice_error: None,
            }))
        }),
    )
}
