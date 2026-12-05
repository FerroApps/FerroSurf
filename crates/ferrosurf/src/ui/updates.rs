//! The update banner under the toolbar and the actions shared with
//! Ajustes → Actualizaciones.

use egui::{RichText, Ui};
use egui_phosphor::regular as icon;
use ferrosurf_core::i18n::{tr, trf};
use ferrosurf_update::{Banner, Phase};

use super::{Palette, widgets};
use crate::window::{AppCmd, Cmd, Disposition, Env};

/// Opens `url` (the release page) in a new foreground tab.
pub fn open_page(cmds: &mut Vec<Cmd>, url: &str) {
    if let Ok(url) = url::Url::parse(url) {
        cmds.push(Cmd::OpenUrl {
            url,
            disposition: Disposition::NewForegroundTab,
        });
    }
}

/// The slim bar under the toolbar, when there is something to say. Never
/// modal: every state can be closed or ignored.
pub fn banner(root: &mut Ui, env: &mut Env, cmds: &mut Vec<Cmd>) {
    let Some(banner) = env.shared.updater.state().banner() else {
        return;
    };
    let pal = Palette::get(root.ctx());
    let tint = match &banner {
        Banner::Available { .. } | Banner::Progress(_) => pal.accent,
        Banner::Ready(_) => pal.ok,
        Banner::Failed(_) => pal.danger,
    };
    egui::Panel::top("update_banner")
        .frame(
            egui::Frame::new()
                .fill(pal.toolbar.lerp_to_gamma(tint, 0.16))
                .inner_margin(egui::Margin::symmetric(12, 4)),
        )
        .show_separator_line(false)
        .show(root, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let label = |ui: &mut Ui, glyph: &str, text: String| {
                    ui.label(RichText::new(glyph).size(16.0).color(tint));
                    ui.label(RichText::new(text).color(pal.text));
                };
                let mut close = true;
                match &banner {
                    Banner::Available {
                        version,
                        self_update,
                        cargo,
                    } => {
                        label(
                            ui,
                            icon::ARROW_CIRCLE_UP,
                            format!("FerroSurf {version} disponible"),
                        );
                        if *self_update {
                            if widgets::accent_button(ui, tr("Actualizar")).clicked() {
                                env.shared.updater.start_install();
                            }
                        } else if *cargo {
                            let command = crate::updater::Updater::cargo_command();
                            ui.label(
                                RichText::new(&command)
                                    .monospace()
                                    .size(11.5)
                                    .color(pal.text_dim),
                            );
                            if widgets::subtle_button(ui, &format!("{}  Copiar", icon::COPY))
                                .clicked()
                            {
                                ui.ctx().copy_text(command);
                            }
                        } else if widgets::accent_button(ui, tr("Descargar")).clicked() {
                            open_page(cmds, &env.shared.updater.release_page());
                        }
                        if widgets::subtle_button(ui, tr("Novedades")).clicked() {
                            open_page(cmds, &env.shared.updater.release_page());
                        }
                    }
                    Banner::Progress(phase) => {
                        close = false;
                        label(ui, icon::DOWNLOAD_SIMPLE, phase.progress_text());
                        if let Some(f) = phase.fraction() {
                            ui.add(egui::ProgressBar::new(f).desired_width(160.0));
                        } else {
                            ui.spinner();
                        }
                        if matches!(phase, Phase::Downloading { .. })
                            && widgets::subtle_button(ui, tr("Cancelar")).clicked()
                        {
                            env.shared.updater.cancel();
                        }
                    }
                    Banner::Ready(version) => {
                        label(
                            ui,
                            icon::CHECK_CIRCLE,
                            trf(
                                tr("FerroSurf {version} está instalado."),
                                &[("version", &version)],
                            ),
                        );
                        if widgets::accent_button(ui, tr("Reiniciar para aplicar")).clicked() {
                            cmds.push(Cmd::App(AppCmd::RestartToUpdate));
                        }
                    }
                    Banner::Failed(e) => {
                        label(
                            ui,
                            icon::WARNING,
                            trf(tr("La actualización falló: {e}"), &[("e", &e)]),
                        );
                        if widgets::subtle_button(ui, tr("Abrir la página de la versión")).clicked()
                        {
                            open_page(cmds, &env.shared.updater.release_page());
                        }
                    }
                }
                if close {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tip = match banner {
                            Banner::Ready(_) => {
                                tr("Más tarde (se aplicará en el próximo arranque)")
                            }
                            Banner::Failed(_) => tr("Cerrar"),
                            _ => tr("No volver a avisar de esta versión"),
                        };
                        if widgets::icon_button(ui, icon::X, tip, true).clicked() {
                            env.shared.updater.dismiss();
                        }
                    });
                }
            });
        });
    if matches!(banner, Banner::Progress(_)) {
        // The worker wakes the loop on progress; keep the spinner moving too.
        root.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }
}
