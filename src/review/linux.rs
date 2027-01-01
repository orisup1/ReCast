use super::{Kind, Workspace, EXAMPLE, PAGE};
use crate::types::AppControl;
use eframe::egui;

#[derive(Default)]
pub(crate) struct Window {
    work: Workspace,
}

impl Window {
    pub fn show(&mut self, ctx: &egui::Context, control: &AppControl) -> bool {
        let mut open = true;
        let input = egui::Id::new("draft_review_input");
        let output = egui::Id::new("draft_review_output");
        let work = &mut self.work;
        work.poll();
        egui::Window::new("Review draft")
            .open(&mut open)
            .default_size([560.0, 455.0])
            .vscroll(true)
            .show(ctx, |ui| {
                if let Some(review) = &mut work.review {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(review.summary());
                        if !review.changes.is_empty() {
                            if ui.button("Select all").clicked() {
                                review.select(true);
                            }
                            if ui.button("Select none").clicked() {
                                review.select(false);
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        for kind in Kind::ALL {
                            if let Some(label) = review.group_action(kind) {
                                if ui.button(label).clicked() {
                                    review.toggle_group(kind);
                                }
                            }
                        }
                    });
                    let mut locate = None;
                    for i in review.visible() {
                        let change = &mut review.changes[i];
                        ui.separator();
                        ui.push_id(i, |ui| {
                            ui.checkbox(
                                &mut change.selected,
                                format!(
                                    "{}  ·  Line {}, column {}",
                                    change.kind.label(),
                                    change.line,
                                    change.column
                                ),
                            );
                            ui.horizontal_wrapped(|ui| {
                                ui.weak(&review.source[change.span.clone()]);
                                ui.label("replace with");
                                ui.strong(&change.replacement);
                                if ui.small_button("Locate").clicked() {
                                    locate = Some(i);
                                }
                            });
                        });
                    }
                    let pages = review.changes.len().div_ceil(PAGE);
                    if pages > 1 {
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(review.page > 0, egui::Button::new("Previous"))
                                .clicked()
                            {
                                review.page -= 1;
                            }
                            ui.label(format!("Page {} of {pages}", review.page + 1));
                            if ui
                                .add_enabled(review.page + 1 < pages, egui::Button::new("Next"))
                                .clicked()
                            {
                                review.page += 1;
                            }
                        });
                    }
                    ui.separator();
                    ui.label("Result   ·   Select and copy the text you want to keep.");
                    let result = review.render();
                    egui::ScrollArea::vertical()
                        .id_source("result")
                        .max_height(185.0)
                        .show(ui, |ui| {
                            let mut shown = egui::TextEdit::multiline(&mut result.as_str())
                                .id(output)
                                .desired_width(f32::INFINITY)
                                .desired_rows(5)
                                .show(ui);
                            if let Some(i) = locate {
                                use egui::text::{CCursor, CCursorRange};
                                let span = review.rendered_span(i);
                                let start = CCursor::new(result[..span.start].chars().count());
                                let end = CCursor::new(result[..span.end].chars().count());
                                shown.response.request_focus();
                                shown
                                    .state
                                    .cursor
                                    .set_char_range(Some(CCursorRange::two(start, end)));
                                shown.state.store(ctx, output);
                                let rect = shown
                                    .galley
                                    .pos_from_cursor(&shown.galley.from_ccursor(start));
                                ui.scroll_to_rect(
                                    rect.translate(shown.galley_pos.to_vec2()),
                                    Some(egui::Align::Center),
                                );
                            }
                        });
                    if ui.button("Edit original").clicked() {
                        work.review = None;
                        egui::TextEdit::store_state(ctx, output, Default::default());
                    }
                } else if work.job.is_some() {
                    ui.spinner();
                    ui.label("Checking layout, spelling and spacing locally…");
                    if ui.button("Cancel review").clicked() {
                        work.job = None;
                    }
                } else {
                    ui.label("Paste up to 64 KiB. Live correction pauses while you edit here.");
                    egui::ScrollArea::vertical()
                        .id_source("draft")
                        .max_height(280.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut work.draft)
                                    .id(input)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(12),
                            );
                        });
                    if !work.error.is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, &work.error);
                    }
                    ui.horizontal(|ui| {
                        let submit = ui.button("Review draft").clicked();
                        let example = ui
                            .add_enabled(work.draft.is_empty(), egui::Button::new("Try example"))
                            .clicked();
                        if example {
                            work.draft = EXAMPLE.into();
                        }
                        if submit || example {
                            let ctx = ctx.clone();
                            work.start(move || ctx.request_repaint());
                        }
                    });
                }
            });
        if !open {
            for id in [input, output] {
                egui::TextEdit::store_state(ctx, id, Default::default());
            }
        }
        control.set_draft_editing(open && work.editing() && ctx.input(|i| i.focused));
        open
    }
}
