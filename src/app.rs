use std::{sync::Arc, time::Duration};

use egui::text::LayoutJob;
use tokio::sync::mpsc;

use crate::llm::{Client, Message, ModelList, Role};

#[derive(serde::Deserialize, serde::Serialize, Default)]
pub struct TemplateApp {
    text_input: String,
    client: Client,
    #[serde(skip)]
    submit_task: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
}

impl TemplateApp {
    /// Called once before the first frame.
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let app: Self = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, eframe::APP_KEY))
            .unwrap_or_default();

        if app.client.model_list.data.is_empty() {
            let load = app.client.refresh_models();
            let ctx = cc.egui_ctx.clone();

            tokio::spawn(async move {
                load.await;
                ctx.request_repaint();
            });
        }

        app
    }
}

impl eframe::App for TemplateApp {
    /// Called by the framework to save state before shutdown.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, self);
    }

    /// Called each time the UI needs repainting, which may be many times per second.
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let finished = self
            .submit_task
            .as_ref()
            .is_some_and(|task| task.is_finished());

        self.client.poll();
        if finished {
            self.submit_task = None;
        }

        egui::Panel::top("top_panel").show(ui, |ui| {
            // The top panel is often a good place for a menu bar:

            egui::MenuBar::new().ui(ui, |ui| {
                // NOTE: no File->Quit on web pages!
                let is_web = cfg!(target_arch = "wasm32");
                if !is_web {
                    ui.menu_button("File", |ui| {
                        if ui.button("Quit").clicked() {
                            ui.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                    ui.add_space(16.0);
                }

                egui::widgets::global_theme_preference_buttons(ui);
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            // The central panel the region left after adding TopPanel's and SidePanel's
            ui.heading("eframe template");

            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - 110.0).max(60.0))
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for turn in &self.client.turns {
                        ui.strong("You");
                        ui.label(&turn.user.content);
                        if !turn.reply.is_empty() {
                            ui.strong("Assistant");
                            ui.label(&turn.reply);
                        }
                        if let Some(error) = &turn.error {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                        ui.separator();
                    }
                    if self
                        .submit_task
                        .as_ref()
                        .is_some_and(|task| task.is_finished())
                    {
                        self.client.poll();
                        self.submit_task = None;
                    }
                });

            ui.separator();

            let model_list = &mut self.client.model_list;
            ui.horizontal(|ui| {
                if self.submit_task.is_some() {
                    ui.spinner();
                }
                egui::ComboBox::from_label("Model")
                    .selected_text(model_list.selected.as_deref().unwrap_or("Select a model"))
                    .show_ui(ui, |ui| {
                        for model in &model_list.data {
                            let selected = model_list.selected.as_ref() == Some(&model.id);
                            if ui.selectable_label(selected, &model.id).clicked() {
                                model_list.selected = Some(model.id.clone());
                            }
                        }
                    });
            });
            if let Some(error) = &self.client.model_error {
                ui.label(error);
            }

            let shift_enter = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
            let input_text = egui::TextEdit::multiline(&mut self.text_input)
                .desired_width(f32::INFINITY)
                .hint_text("Type something!")
                .return_key(shift_enter)
                .show(ui);

            if input_text.response.has_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift)
            {
                self.submit_task = self.client.submit(&self.text_input).ok();
                self.text_input.clear();
            }
        });
    }
}
