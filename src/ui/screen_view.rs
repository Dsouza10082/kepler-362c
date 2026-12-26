use super::*;

impl Desktop {
    pub(super) fn screen(&mut self, ui: &mut Ui) {
        let allowed = *self
            .screen_access
            .get_or_insert_with(crate::screen::authorized);
        let enabled = self.ready && !self.busy;
        ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                if self.region.is_none() {
                    self.mascot.show(ui, 72., self.prefs.reduced);
                    ui.label(label("Review a screenshot", 21., TEXT).strong());
                }
                ui.label(label("The preview goes to the remote service with the question you send here, or speak while the editor is empty.", 14., DIM));
                ui.add_space(6.);
                if let Some((_, tex)) = &self.region {
                    ui.add(
                        Image::new(tex)
                            .max_size(vec2(ui.available_width(), 195.))
                            .corner_radius(8),
                    );
                    if ui.add_enabled(!self.busy, button("Discard preview")).clicked() {
                        self.region = None
                    }
                }
                if crate::screen::picker_available() && ui.add_enabled(enabled, button("Choose window")).clicked() {
                    match crate::screen::WindowSelection::present() {
                        Ok(selection) => self.action(Action::PickWindow(selection)),
                        Err(e) => {
                            self.notice = e.to_string();
                            self.error = true;
                        }
                    }
                }
                if allowed {
                    if ui.add_enabled(enabled, button("Select region")).clicked() {
                        self.action(Action::Capture)
                    }
                } else if self.region.is_none() {
                    ui.collapsing("Region capture options", |ui| {
                        ui.label(label("macOS hasn't confirmed direct region access for this build. You can still paste a screenshot.", 14., DIM));
                        if ui.link("Check access again").clicked() {
                            self.screen_access = None;
                        }
                        if ui.link("Open Screen Recording settings").clicked()
                            && let Err(e) = crate::screen::settings() {
                                self.notice = e.to_string();
                                self.error = true;
                            }
                    });
                }
                ui.add_space(4.);
                ui.label(label(
                    &format!("Copy an area with {SCREENSHOT_KEYS}."),
                    14.,
                    DIM,
                ));
                if ui.add_enabled(enabled, button("Paste screenshot")).clicked() {
                    self.action(Action::PasteImage)
                }
            });
        });
    }
}
