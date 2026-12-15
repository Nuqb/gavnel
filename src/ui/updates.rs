use super::views::section;
use super::*;
use crate::update::State;
use std::path::Path;

fn banner(ui: &mut egui::Ui, version: &str, ready: bool) -> bool {
    let id = egui::Id::unique("dismissed-update");
    let dismissed = ui.ctx().data(|data| data.get_temp::<(String, bool)>(id));
    if dismissed.is_some_and(|(v, downloaded)| v == version && downloaded == ready) {
        return false;
    }
    let title = i18n::message("Gavnel {version} is available", &[("version", version)]);
    let mut open = false;
    egui::Frame::new()
        .fill(ACCENT_DARK)
        .stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.55)))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_height(35.0);
                let (icon, _) = ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
                views::paint_icon(ui.painter(), icon, views::Glyph::Refresh, ACCENT);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    open = views::orange_button(ui, "Updates").clicked();
                    if ui.button(tr("Dismiss")).clicked() {
                        ui.ctx()
                            .data_mut(|data| data.insert_temp(id, (version.to_owned(), ready)));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(title).strong().color(TEXT)).truncate(),
                        );
                    });
                });
            });
        });
    ui.add_space(12.0);
    open
}

impl Gavnel {
    pub(super) fn update_notice(&mut self, ui: &mut egui::Ui) {
        if self.page == Page::Settings && self.settings_page == SettingsPage::General {
            return;
        }
        let (version, ready) = match &self.updates.state {
            State::Available(release) => (&release.version, false),
            State::Ready(prepared) => (&prepared.release.version, true),
            _ => return,
        };
        if banner(ui, &version.to_string(), ready) {
            self.page = Page::Settings;
            self.settings_page = SettingsPage::General;
        }
    }
    pub(super) fn update_settings(&mut self, ui: &mut egui::Ui) {
        self.updates.poll(ui.ctx(), false);
        section(ui, tr("Updates"), |ui| {
            ui.label(i18n::message(
                "Installed version: {version}",
                &[("version", env!("CARGO_PKG_VERSION"))],
            ));
            ui.add_space(8.0);
            self.update_controls(ui);
        });
    }
    fn update_controls(&mut self, ui: &mut egui::Ui) {
        match &self.updates.state {
            State::Checking => {
                ui.spinner();
                ui.label(tr("Checking for updates..."));
            }
            State::Current => {
                ui.label(tr("You have the latest version."));
            }
            State::Available(release) => {
                ui.label(i18n::message(
                    "Gavnel {version} is available",
                    &[("version", &release.version.to_string())],
                ));
                let release = release.clone();
                if ui.link(tr("Release notes")).clicked() {
                    let _ = platform::open(Path::new(&release.url));
                }
                if ui
                    .add_enabled(
                        self.updates.installed,
                        egui::Button::new(tr("Download update")),
                    )
                    .clicked()
                {
                    self.updates.download(release, ui.ctx());
                }
            }
            State::Downloading { received, total } => {
                ui.add(
                    egui::ProgressBar::new(received.load(Ordering::Relaxed) as f32 / *total as f32)
                        .show_percentage(),
                );
                ui.label(tr("Downloading and verifying update..."));
            }
            State::Ready(_) => {
                ui.label(tr("Update verified. Restart when you are ready; pending recordings will finish saving."));
                if ui.button(tr("Restart to update")).clicked() {
                    match self
                        .apply_preferences(false)
                        .and_then(|()| self.updates.restart())
                    {
                        Ok(()) => self.window_actions.exit(),
                        Err(error) => self.message = format!("{error:#}"),
                    }
                }
            }
            State::Failed(error) => {
                ui.colored_label(DANGER, error);
            }
            State::Idle => {}
        }
        if !matches!(
            self.updates.state,
            State::Checking | State::Downloading { .. } | State::Ready(_)
        ) && ui.button(tr("Check for updates")).clicked()
        {
            self.updates.check(ui.ctx());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_banner_opens_settings_and_dismisses_only_this_offer() {
        let ctx = egui::Context::default();
        super::super::theme::apply(&ctx);
        let frame = |version: &str, ready, events| {
            let mut open = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(620.0, 110.0),
                )),
                events,
                ..Default::default()
            };
            let output = super::super::test_render::run(&ctx, input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    open = banner(ui, version, ready);
                });
            });
            (open, output)
        };
        let find = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(text) if text.galley.text().contains(label) => {
                    Some(text.visual_bounding_rect())
                }
                _ => None,
            })
        };
        let (_, first) = frame("1.2.3", false, vec![]);
        let title = find(&first, "1.2.3").unwrap();
        let dismiss = find(&first, tr("Dismiss")).unwrap();
        let updates = find(&first, tr("Updates")).unwrap();
        assert!(!title.intersects(dismiss) && !dismiss.intersects(updates));
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            };
            frame(
                "1.2.3",
                false,
                vec![egui::Event::PointerMoved(pos), button(true)],
            );
            frame("1.2.3", false, vec![button(false)]).0
        };
        assert!(click(updates.center()));
        assert!(!click(dismiss.center()));
        assert!(find(&frame("1.2.3", false, vec![]).1, "1.2.3").is_none());
        assert!(find(&frame("1.2.3", true, vec![]).1, "1.2.3").is_some());
        assert!(find(&frame("1.2.4", false, vec![]).1, "1.2.4").is_some());
    }
}
