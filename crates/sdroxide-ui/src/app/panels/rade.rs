//! The FreeDV / RADE digital-voice panel.
//!
//! There is no text to show and no decode list to draw, so the panel is a
//! status view: sync state, SNR, and the reporting the mode does to FreeDV
//! Reporter on the operator's behalf.

use crate::i18n::tr;
use eframe::egui::{self, RichText};
use sdroxide_types::Command;

use crate::app::{SdroxideApp, tx_gated};

/// How far from our own frequency a station may be and still be listed.
const NEARBY_HZ: u64 = 1_000;
/// Column positions of the station list, from its left edge. The first four
/// are narrow enough for a phone.
const KM_RIGHT_X: f32 = 145.0;
const STATUS_X: f32 = 165.0;
const SNR_RIGHT_X: f32 = 255.0;
/// Where software and message go: on the same line from [`ONE_LINE_W`] on,
/// otherwise on a second one.
const VERSION_X: f32 = 275.0;
const VERSION_W: f32 = 245.0;
const ONE_LINE_W: f32 = 760.0;
const ROW_H: f32 = 18.0;

/// One line of the station list: the text of each column.
struct StationCells<'a> {
    call: &'a str,
    km: &'a str,
    status: &'a str,
    snr: &'a str,
    version: &'a str,
    message: &'a str,
}

fn station_row(
    ui: &mut egui::Ui,
    tint: Option<egui::Color32>,
    c: &StationCells,
    color: egui::Color32,
) -> egui::Response {
    let width = ui.available_width();
    let one_line = width >= ONE_LINE_W;
    let two_lines = !one_line && !(c.version.is_empty() && c.message.is_empty());
    let height = if two_lines { 2.0 * ROW_H } else { ROW_H };
    // No gap between rows: the tint is what separates them.
    let (r, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let p = ui.painter_at(r);
    if let Some(tint) = tint {
        p.rect_filled(r, 0.0, tint);
    }
    let font = egui::FontId::monospace(12.0);
    let first = r.top() + ROW_H / 2.0;
    let left = egui::Align2::LEFT_CENTER;
    let right = egui::Align2::RIGHT_CENTER;
    for (text, x, align) in [
        (c.call, 4.0, left),
        (c.km, KM_RIGHT_X, right),
        (c.status, STATUS_X, left),
        (c.snr, SNR_RIGHT_X, right),
    ] {
        p.text(egui::pos2(r.left() + x, first), align, text, font.clone(), color);
    }
    if one_line {
        // Clipped to its column, so a long one cannot run into the message.
        let column = egui::Rect::from_min_size(
            egui::pos2(r.left() + VERSION_X, r.top()),
            egui::vec2(VERSION_W, ROW_H),
        );
        ui.painter_at(column).text(column.left_center(), left, c.version, font.clone(), color);
        let x = r.left() + VERSION_X + VERSION_W + 12.0;
        p.text(egui::pos2(x, first), left, c.message, font, color);
    } else if two_lines {
        let text = match (c.version.is_empty(), c.message.is_empty()) {
            (false, false) => format!("{} · {}", c.message, c.version),
            (false, true) => c.version.to_string(),
            _ => c.message.to_string(),
        };
        let at = egui::pos2(r.left() + 16.0, first + ROW_H);
        p.text(at, left, text, egui::FontId::monospace(11.0), color);
    }
    resp
}

impl SdroxideApp {
    pub(in crate::app) fn rade_panel(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        _panel_h: f32,
    ) {
        let status = self.digi_status.clone();
        let rade = status.as_ref().and_then(|s| s.rade).unwrap_or_default();
        let transmitting = status.as_ref().map(|s| s.transmitting).unwrap_or(false);
        // The last callsign decoded from a remote station's text channel. The
        // controller has always carried it in `dx_call` (and reported it to
        // FreeDV Reporter from the same place) — this is where it reaches the
        // operator. It is `None` while transmitting: our own over is not a
        // station being heard.
        let dx_call = status.as_ref().and_then(|s| s.dx_call.clone());

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(tr!("rade-rade")).size(11.0).strong().color(crate::theme::CYAN()),
            );
            ui.label(
                RichText::new(tr!("rade-freedv-digital-voice"))
                    .size(10.5)
                    .color(crate::theme::CYAN_DIM()),
            );
            crate::chrome::row_tail(ui, |ui| {
                if transmitting {
                    ui.label(
                        RichText::new(tr!("rade-tx"))
                            .size(11.0)
                            .strong()
                            .color(crate::theme::ALERT()),
                    );
                    ui.add_space(8.0);
                }
                // Silence the raw signal, leaving only decoded speech audible.
                let muted = self.digi_cfg_edit.rade_mute_analog;
                let resp = crate::chrome::chip(
                    ui,
                    muted,
                    RichText::new(tr!("rade-mute-analog")).size(10.5),
                );
                if resp.clicked() && self.digi_cfg_seeded {
                    self.digi_cfg_edit.rade_mute_analog = !muted;
                    cmds.push(Command::SetDigiConfig(self.digi_cfg_edit.clone()));
                }
                resp.on_hover_text(tr!("rade-mute-demodulated-audio-so-only"));
            });
        });
        ui.add_space(8.0);

        // Sync lamp + link readouts.
        ui.horizontal(|ui| {
            let (lamp, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
            let lit = rade.sync && !transmitting;
            ui.painter_at(lamp).circle_filled(
                lamp.center(),
                5.5,
                if lit { crate::theme::GREEN() } else { crate::theme::gray(48) },
            );
            ui.label(
                RichText::new(if transmitting {
                    tr!("rade-transmitting")
                } else if rade.sync {
                    tr!("rade-sync")
                } else {
                    String::from("searching")
                })
                .size(12.0)
                .strong()
                .color(if lit {
                    crate::theme::GREEN()
                } else {
                    crate::theme::gray(130)
                }),
            );
            ui.add_space(16.0);
            let dim = crate::theme::gray(150);
            if rade.sync && !transmitting {
                ui.label(
                    RichText::new(tr!("rade-snr-db", snr_db = format!("{:.0}", rade.snr_db)))
                        .size(12.0)
                        .color(crate::theme::TEXT_STRONG()),
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(tr!(
                        "rade-offset-hz",
                        freq_offset_hz = format!("{:+.0}", rade.freq_offset_hz)
                    ))
                    .size(11.0)
                    .color(dim),
                )
                .on_hover_text(tr!("rade-how-far-received-signal-sits"));
            } else {
                ui.label(RichText::new(tr!("rade-snr")).size(12.0).color(dim));
            }
            // Off frequency by more than the modem pulls in: it can tell which
            // way, and says so, but will not sync until the dial moves.
            if !rade.sync && !transmitting && rade.mistune != 0 {
                ui.add_space(12.0);
                let text = if rade.mistune > 0 {
                    tr!("rade-mistune-high")
                } else {
                    tr!("rade-mistune-low")
                };
                ui.label(RichText::new(text).size(12.0).strong().color(crate::theme::YELLOW()))
                    .on_hover_text(tr!("rade-mistune-tip"));
            }
            // Who we last heard, from the text channel the station streams
            // through its over — the only way a RADE station names itself.
            // Held for a minute past the signal, then dropped by the
            // controller.
            if let Some(call) = &dx_call {
                ui.add_space(12.0);
                ui.label(
                    RichText::new(tr!("rade-heard", call = call))
                        .size(12.0)
                        .strong()
                        .color(crate::theme::GREEN()),
                )
                .on_hover_text(tr!("rade-callsign-station-streams"));
            }
            // The two stations' combined clock error: held after the over, and
            // worth a warning past ±125 ppm.
            if rade.clock_offset_ppm != 0.0 && !transmitting {
                ui.add_space(12.0);
                let ppm = rade.clock_offset_ppm;
                ui.label(
                    RichText::new(tr!("rade-clock-ppm", ppm = format!("{ppm:+.0}")))
                        .size(11.0)
                        .color(if ppm.abs() > 125.0 { crate::theme::YELLOW() } else { dim }),
                )
                .on_hover_text(tr!("rade-clock-tip"));
            }
        });
        ui.add_space(8.0);

        // Decoded-speech level.
        {
            let (bar, _) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
            let p = ui.painter_at(bar);
            p.rect_filled(bar, 0.0, crate::theme::gray(22));
            let level = rade.rx_level.clamp(0.0, 1.0);
            if level > 0.0 && !transmitting {
                let mut fill = bar;
                fill.set_width(bar.width() * level);
                p.rect_filled(fill, 0.0, crate::theme::CYAN());
            }
        }
        ui.add_space(12.0);

        // Transmit. `DigiTxActive` is the same command the main PTT button ends
        // up sending in this mode, so the two stay in step.
        let tx_ok = self.tx_capable();
        ui.horizontal(|ui| {
            let label = if transmitting { tr!("rade-stop-talking") } else { tr!("rade-talk-ptt") };
            let resp = tx_gated(ui, tx_ok, |ui| {
                crate::chrome::chip_accent(
                    ui,
                    transmitting,
                    RichText::new(label).size(13.0).strong(),
                    crate::theme::ALERT(),
                    crate::theme::TEXT_STRONG(),
                )
            });
            if resp.clicked() {
                cmds.push(Command::DigiTxActive(!transmitting));
            }
            resp.on_hover_text(tr!("rade-open-close-rade-over-modem"));
            ui.add_space(10.0);
        });
        ui.add_space(12.0);

        // The station list and the notes below it share what height is left.
        egui::ScrollArea::vertical().id_salt("rade-stations").auto_shrink(false).show(ui, |ui| {
            if let Some(station) = self.rade_station_list(ui) {
                self.log_freedv_station(&station);
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(tr!("rade-occupies-roughly-1060"))
                    .size(10.5)
                    .color(crate::theme::gray(125)),
            );
            if rade.dropped > 0 {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(tr!(
                        "rade-samples-dropped-between-receiver-decoder",
                        dropped = rade.dropped
                    ))
                    .size(10.5)
                    .color(crate::theme::YELLOW()),
                );
            }
        });
    }

    /// Who else FreeDV Reporter has on this frequency, nearest first. A row is
    /// tinted while that station transmits, or while it reports receiving
    /// something. Returns the station that was clicked.
    fn rade_station_list(&self, ui: &mut egui::Ui) -> Option<sdroxide_types::FreeDvStation> {
        let ours = self.state.tx_freq_hz().round().max(0.0) as u64;
        let my_grid = &self.digi_cfg_edit.my_grid;
        let mut rows: Vec<_> = self
            .freedv_stations
            .iter()
            .filter(|s| s.freq_hz.abs_diff(ours) <= NEARBY_HZ)
            .map(|s| (sdroxide_types::grid_distance_km(my_grid, &s.grid), s))
            .collect();
        if rows.is_empty() {
            // Switched off, the reporter knows of nobody anywhere.
            let off = self.net_cfg_seeded && !self.net_cfg_edit.freedv_reporter.enabled;
            let text = if off { tr!("rade-reporter-off") } else { tr!("rade-no-stations") };
            ui.label(RichText::new(text).size(11.0).color(crate::theme::gray(125)));
            return None;
        }
        // Unknown distances last. The list arrives sorted by callsign, and the
        // sort is stable, so equal distances stay in that order.
        rows.sort_by(|a, b| a.0.unwrap_or(f64::MAX).total_cmp(&b.0.unwrap_or(f64::MAX)));

        ui.spacing_mut().item_spacing.y = 1.0;
        let wide = ui.available_width() >= ONE_LINE_W;
        let (call, status, snr) =
            (tr!("rade-col-call"), tr!("rade-col-status"), tr!("rade-col-snr"));
        let (version, message) = (tr!("rade-col-version"), tr!("rade-col-message"));
        let header = StationCells {
            call: &call,
            km: "km",
            status: &status,
            snr: &snr,
            // The second line of a narrow list goes without a heading.
            version: if wide { &version } else { "" },
            message: if wide { &message } else { "" },
        };
        station_row(ui, None, &header, crate::theme::gray(125));
        let mut clicked = None;
        for (km, s) in rows {
            // Transmitting wins, as on the reporter's own page.
            let (tint, status, snr) = if s.tx {
                (Some(crate::theme::ALERT().gamma_multiply(0.35)), "TX", None)
            } else {
                // Yellow for a weak one, at or below 0 dB.
                let tint = s.rx_snr_db.map(|db| {
                    let color = if db > 0 { crate::theme::GREEN() } else { crate::theme::YELLOW() };
                    color.gamma_multiply(0.30)
                });
                (tint, "RX", s.rx_snr_db)
            };
            let snr = snr.map(|db| format!("{db} dB")).unwrap_or_default();
            let km = km.map(|km| format!("{km:.0}")).unwrap_or_default();
            // Free text from a stranger: keep it to its one line.
            let message = s.message.replace(['\r', '\n'], " ");
            let cells = StationCells {
                call: &s.call,
                km: &km,
                status,
                snr: &snr,
                version: &s.version,
                message: &message,
            };
            let resp = station_row(ui, tint, &cells, crate::theme::TEXT_STRONG())
                .interact(egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                clicked = Some(s.clone());
            }
            // Whatever the width cut off.
            if !message.is_empty() || !s.version.is_empty() {
                resp.on_hover_text(format!("{message}\n{}", s.version).trim().to_string());
            }
        }
        clicked
    }
}
