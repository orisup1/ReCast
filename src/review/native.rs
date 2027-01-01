//! One editable draft, then a stable list of opt-in changes and a selectable result.

use super::{Kind, Workspace, EXAMPLE, PAGE};
use crate::platform::desktop::{Element as E, Kind as K, Window as Form};
use crate::types::AppControl;
use std::sync::Arc;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};

pub(crate) struct Window {
    pub form: Form,
    work: Workspace,
    control: Arc<AppControl>,
    proxy: EventLoopProxy<()>,
    last_size: [f64; 2],
}

impl Drop for Window {
    fn drop(&mut self) {
        self.control.set_draft_editing(false);
    }
}

impl Window {
    pub fn new(
        target: &EventLoopWindowTarget<()>,
        proxy: EventLoopProxy<()>,
        control: Arc<AppControl>,
    ) -> Result<Self, String> {
        let form = Form::new(
            target,
            proxy.clone(),
            "ReCast — Review draft",
            [840.0, 670.0],
            [690.0, 550.0],
        )?;
        let mut window = Self {
            form,
            work: Workspace::default(),
            control,
            proxy,
            last_size: [0.0; 2],
        };
        window.update()?;
        window.form.show();
        window.form.focus(10);
        window.control.set_draft_editing(true);
        Ok(window)
    }

    pub fn update(&mut self) -> Result<bool, String> {
        self.control
            .set_draft_editing(self.work.editing() && self.form.active());
        let mut locate = None;
        let actions = self.form.actions();
        let was_editing = self.work.editing();
        let pending = self.work.job.is_some();
        let size = self.form.size();
        self.work.poll();
        if actions.is_empty() && pending == self.work.job.is_some() && size == self.last_size {
            return Ok(false);
        }
        for action in actions {
            if action == 1 {
                return Ok(true);
            }
            if action == 2 {
                self.work.review = None;
                self.work.job = None;
                break;
            }
            if let Some(review) = &mut self.work.review {
                match action {
                    20 => review.select(true),
                    21 => review.select(false),
                    id @ 30..=32 => review.toggle_group(Kind::ALL[(id - 30) as usize]),
                    22 => review.page = review.page.saturating_sub(1),
                    23 if review.visible().end < review.changes.len() => review.page += 1,
                    id @ 200..=203 => {
                        locate = review.visible().nth((id - 200) as usize);
                    }
                    id @ 1000.. => {
                        let index = (id - 1000) as usize;
                        if review.visible().contains(&index) {
                            review.changes[index].selected = self.form.checked(id);
                        }
                    }
                    _ => (),
                }
            } else if self.work.editing() && matches!(action, 11 | 12) {
                match self.form.draft(10) {
                    Err(error) => self.work.error = error,
                    Ok(draft) if action == 12 && !draft.is_empty() => {
                        self.work.error = "Clear the field before loading the example.".into();
                    }
                    Ok(draft) => {
                        self.work.draft = if action == 12 { EXAMPLE.into() } else { draft };
                        let proxy = self.proxy.clone();
                        self.work.start(move || {
                            let _ = proxy.send_event(());
                        });
                    }
                }
                break;
            }
        }
        self.control
            .set_draft_editing(self.work.editing() && self.form.active());
        self.render(size)?;
        self.last_size = size;
        if let (Some(i), Some(review)) = (locate, &self.work.review) {
            self.form
                .select_text(9, &review.render(), review.rendered_span(i));
        }
        if !was_editing && self.work.editing() {
            self.form.focus(10);
        }
        Ok(false)
    }

    fn render(&mut self, [width, height]: [f64; 2]) -> Result<(), String> {
        let content = width - 48.0;
        let bottom = height - 54.0;
        let mut scene = vec![E::new(
            1,
            K::Button,
            "Close",
            [width - 122.0, bottom, 98.0, 32.0],
        )];
        if let Some(review) = &self.work.review {
            let count = review.changes.len();
            let pages = count.div_ceil(PAGE).max(1);
            scene.extend([
                E::new(
                    3,
                    K::Heading,
                    review.summary(),
                    [24.0, 20.0, content - 260.0, 30.0],
                ),
                E::new(
                    20,
                    K::Button,
                    "Select all",
                    [width - 264.0, 16.0, 114.0, 32.0],
                )
                .enabled(count > 0),
                E::new(
                    21,
                    K::Button,
                    "Select none",
                    [width - 144.0, 16.0, 120.0, 32.0],
                )
                .enabled(count > 0),
                E::new(2, K::Button, "Edit original", [24.0, bottom, 148.0, 32.0]),
            ]);
            let mut y = 62.0;
            if count > 0 {
                let mut x = 24.0;
                for (i, kind) in Kind::ALL.into_iter().enumerate() {
                    if let Some(label) = review.group_action(kind) {
                        scene.push(E::new(
                            30 + i as u16,
                            K::Button,
                            label,
                            [x, y - 6.0, 202.0, 32.0],
                        ));
                        x += 210.0;
                    }
                }
                y += 36.0;
                let col = (content - 296.0) / 2.0;
                scene.extend([
                    E::new(
                        4,
                        K::Label,
                        "Use     Type · Line, column",
                        [24.0, y, 206.0, 22.0],
                    ),
                    E::new(5, K::Label, "Original", [232.0, y, col, 22.0]),
                    E::new(6, K::Label, "Replacement", [232.0 + col, y, col, 22.0]),
                ]);
                y += 26.0;
                let first_row = y;
                for (row, i) in review.visible().enumerate() {
                    let change = &review.changes[i];
                    let id = 100 + 2 * row as u16;
                    scene.push(E::new(
                        200 + row as u16,
                        K::Button,
                        "Locate",
                        [width - 106.0, y, 82.0, 30.0],
                    ));
                    scene.extend([
                        E::new(
                            1000 + i as u16,
                            K::Check(change.selected),
                            format!(
                                "{}  ·  {}, {}",
                                change.kind.label(),
                                change.line,
                                change.column
                            ),
                            [24.0, y, 198.0, 30.0],
                        ),
                        E::new(
                            id,
                            K::Label,
                            &review.source[change.span.clone()],
                            [232.0, y + 4.0, col - 12.0, 36.0],
                        )
                        .directional(),
                        E::new(
                            id + 1,
                            K::Label,
                            &change.replacement,
                            [232.0 + col, y + 4.0, col, 36.0],
                        )
                        .directional(),
                    ]);
                    y += 42.0;
                }
                if pages > 1 {
                    y = first_row + PAGE as f64 * 42.0;
                    scene.extend([
                        E::new(22, K::Button, "Previous", [24.0, y, 112.0, 32.0])
                            .enabled(review.page > 0),
                        E::new(
                            7,
                            K::Label,
                            format!("Page {} of {pages}", review.page + 1),
                            [152.0, y + 6.0, 150.0, 24.0],
                        ),
                        E::new(23, K::Button, "Next", [312.0, y, 98.0, 32.0])
                            .enabled(review.page + 1 < pages),
                    ]);
                    y += 44.0;
                }
            }
            scene.push(E::new(
                8,
                K::Label,
                "Result   ·   Select and copy the text you want to keep.",
                [24.0, y, content, 24.0],
            ));
            y += 28.0;
            scene.push(E::new(
                9,
                K::Text("Reviewed draft"),
                review.render(),
                [24.0, y, content, bottom - y - 16.0],
            ));
        } else if self.work.job.is_some() {
            scene.extend([
                E::new(
                    3,
                    K::Heading,
                    "Checking your draft…",
                    [24.0, 22.0, content, 32.0],
                ),
                E::new(
                    4,
                    K::Label,
                    "Checking layout, spelling and spacing locally.",
                    [24.0, 62.0, content, 30.0],
                ),
                E::new(2, K::Button, "Cancel review", [24.0, bottom, 152.0, 32.0]),
            ]);
        } else {
            scene.extend([
                E::new(3,K::Heading,"Review an English or Hebrew draft",[24.0,20.0,content,32.0]),
                E::new(4,K::Label,"Paste up to 64 KiB. Review runs locally. Live correction pauses while you edit here.",[24.0,59.0,content,42.0]),
                E::new(10,K::Draft,&self.work.draft,[24.0,106.0,content,bottom-158.0]),
                E::new(5,K::Label,&self.work.error,[24.0,bottom-44.0,content,38.0]),
                E::new(11,K::Button,"Review draft",[24.0,bottom,150.0,32.0]),
                E::new(12,K::Button,"Try example",[184.0,bottom,142.0,32.0]),
            ]);
        }
        self.form.render(scene)
    }
}
