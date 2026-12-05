//! The external transmit/receive switch: the relay that gets the SDR out of the
//! way while this radio transmits.
//!
//! A tab of its own rather than another section under Servers, where the
//! rotator lives. The panel is large — a channel table, the sequencer's
//! timings, a test button apiece — and it is the one page in this dialog whose
//! being hard to find could cost somebody a front end.
//!
//! Three things this panel has to say, and it says them in this order because
//! that is the order they matter:
//!
//! 1. what the switch will actually do, spelled out, because the ordering is
//!    *derived* from the timings rather than typed;
//! 2. that the polarity is a wiring decision and not a preference, because it
//!    is the only fail-safe that survives the program dying;
//! 3. that a transceiver keyed at its own microphone is seen late, and what to
//!    do about it.

use crate::i18n::{Tr, tr};
use eframe::egui::{self, Color32, ComboBox, RichText};
use sdroxide_types::{
    FailSafe, RelayChannel, RelayConfig, RelayDevice, RelayFamily, RelayLink, RelayRole,
    RelayStatus, SenseLine,
};

use crate::chrome::StyledCombo;

const GOOD: Color32 = Color32::from_rgb(90, 200, 110);
const BAD: Color32 = Color32::from_rgb(230, 90, 80);
const WARN: Color32 = Color32::from_rgb(230, 180, 80);

#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn settings_relay_tab(
    ui: &mut egui::Ui,
    cfg: &mut RelayConfig,
    seeded: bool,
    status: &RelayStatus,
    serial_ports: &[String],
    devices: &[RelayDevice],
    apply: &mut bool,
    test: &mut Option<u8>,
    remote: bool,
) {
    ui.label(
        RichText::new(tr!("settings-relay-transmit-receive-switch"))
            .size(14.0)
            .strong()
            .color(crate::theme::CYAN()),
    );
    ui.add_space(4.0);
    if !seeded {
        ui.label(RichText::new(tr!("settings-relay-waiting-station-s-t-r")).weak());
        return;
    }
    ui.label(RichText::new(tr!("settings-relay-closes-contact-while-station-transmits")).weak());
    ui.add_space(4.0);
    ui.label(RichText::new(tr!("settings-relay-belongs-this-radio-only")).weak());
    ui.add_space(8.0);

    // ── the link ────────────────────────────────────────────────────────────
    egui::Grid::new("relay-link-grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
        ui.label(tr!("settings-relay-hardware"));
        ComboBox::from_id_salt("relay-link").width(260.0).selected_text(cfg.link.tr()).show_styled(
            ui,
            |ui| {
                for l in [
                    RelayLink::Off,
                    RelayLink::Serial,
                    RelayLink::SerialLines,
                    RelayLink::Hid,
                    RelayLink::Cm108,
                    RelayLink::Gpio,
                    RelayLink::Command,
                ] {
                    if ui.selectable_label(cfg.link == l, l.tr()).clicked() {
                        cfg.link = l;
                    }
                }
            },
        );
        ui.end_row();

        if cfg.link == RelayLink::Serial {
            ui.label(tr!("settings-relay-board"));
            ComboBox::from_id_salt("relay-family")
                .width(260.0)
                .selected_text(cfg.family.label())
                .show_styled(ui, |ui| {
                    for f in [RelayFamily::Lcus, RelayFamily::KMtronic, RelayFamily::Numato] {
                        if ui.selectable_label(cfg.family == f, f.label()).clicked() {
                            cfg.family = f;
                            cfg.serial.baud = f.baud();
                        }
                    }
                })
                .response
                .on_hover_text(tr!("settings-relay-lcus-four-byte-a0-command"));
            ui.end_row();
        }

        if cfg.link.uses_serial_port() {
            ui.label(tr!("settings-relay-port"));
            let shown = if cfg.serial.path.is_empty() {
                tr!("settings-relay-choose")
            } else {
                cfg.serial.path.clone()
            };
            // The list is of the *engine's* machine. Where that is elsewhere the
            // stored path is still worth showing — it says which port the switch
            // is on — but there is nothing here to choose from.
            ComboBox::from_id_salt("relay-port").width(260.0).selected_text(shown).show_styled(
                ui,
                |ui| {
                    for p in serial_ports {
                        if ui.selectable_label(&cfg.serial.path == p, p).clicked() {
                            cfg.serial.path = p.clone();
                        }
                    }
                },
            );
            ui.end_row();
        }

        if cfg.link.uses_device_list() {
            ui.label(tr!("settings-relay-device"));
            let shown = if cfg.device.is_empty() {
                tr!("settings-relay-choose")
            } else {
                devices
                    .iter()
                    .find(|d| d.key == cfg.device)
                    .map(|d| d.label.clone())
                    .unwrap_or_else(|| cfg.device.clone())
            };
            ComboBox::from_id_salt("relay-device").width(260.0).selected_text(shown).show_styled(
                ui,
                |ui| {
                    for d in devices.iter().filter(|d| d.link == cfg.link) {
                        if ui.selectable_label(cfg.device == d.key, &d.label).clicked() {
                            cfg.device = d.key.clone();
                        }
                    }
                },
            );
            ui.end_row();
        }

        if cfg.link == RelayLink::Cm108 {
            ui.label(tr!("settings-relay-gpio-pin"));
            ui.add(egui::DragValue::new(&mut cfg.cm108_pin).range(1..=8))
                .on_hover_text(tr!("settings-relay-pin-3-every-homebrew-plan"));
            ui.end_row();
        }

        if cfg.link == RelayLink::Gpio {
            ui.label(tr!("settings-relay-gpio-chip"));
            crate::chrome::field(
                ui,
                egui::TextEdit::singleline(&mut cfg.device)
                    .desired_width(260.0)
                    .hint_text("/dev/gpiochip0"),
            )
            .on_hover_text(tr!("settings-relay-linux-only-gpiodetect-lists-chips"));
            ui.end_row();
        }

        if cfg.link == RelayLink::Command {
            // Programs on the station's computer: shown to a remote client,
            // never edited by one (the station keeps its own anyway).
            ui.label(tr!("settings-relay-transmit"));
            ui.add_enabled_ui(!remote, |ui| {
                crate::chrome::field(
                    ui,
                    egui::TextEdit::singleline(&mut cfg.tx_cmd)
                        .desired_width(260.0)
                        .hint_text("usbrelay 1_1=1"),
                )
            });
            ui.end_row();
            ui.label(tr!("settings-relay-receive"));
            ui.add_enabled_ui(!remote, |ui| {
                crate::chrome::field(
                    ui,
                    egui::TextEdit::singleline(&mut cfg.rx_cmd)
                        .desired_width(260.0)
                        .hint_text("usbrelay 1_1=0"),
                )
            });
            ui.end_row();
        }
    });

    if cfg.link == RelayLink::Off {
        ui.add_space(8.0);
        ui.label(RichText::new(tr!("settings-relay-nothing-switched")).weak());
        ui.add_space(8.0);
        apply_button(ui, apply);
        return;
    }

    if cfg.link == RelayLink::Command {
        ui.add_space(4.0);
        if remote {
            ui.label(RichText::new(tr!("settings-relay-commands-remote")).weak());
        }
        ui.label(
            RichText::new(tr!("settings-relay-starting-program-costs-unpredictable-amount")).weak(),
        );
    }

    // ── the channels ────────────────────────────────────────────────────────
    ui.add_space(10.0);
    ui.label(RichText::new(tr!("settings-relay-contacts")).strong());
    ui.add_space(4.0);
    if cfg.link == RelayLink::SerialLines {
        ui.label(RichText::new(tr!("settings-relay-contact-1-rts-contact-2")).weak());
        ui.add_space(4.0);
    }
    let busy = status.keyed;
    let gpio = cfg.link == RelayLink::Gpio;
    // One line per contact *number*, so contact 3 drives `gpio_lines[2]` — the
    // driver indexes it that way, and a table with a gap in it would otherwise
    // operate the wrong pin.
    if gpio {
        let want = cfg.channels.iter().map(|c| usize::from(c.index)).max().unwrap_or(0);
        if cfg.gpio_lines.len() < want {
            cfg.gpio_lines.resize(want, 0);
        }
    }
    // Not offered where every contact is one on/off — see
    // `RelayLink::switches_contacts_separately`. A contact that already has
    // the job keeps showing it, so the refusal below names something visible.
    let band_decoder_ok = cfg.link.switches_contacts_separately();
    let name_width = ui
        .painter()
        .layout_no_wrap(
            "SDR_RX_GND00".into(),
            egui::FontSelection::Default.resolve(ui.style()),
            Color32::TRANSPARENT,
        )
        .size()
        .x
        + 8.0;
    let mut remove: Option<usize> = None;
    let cols = if gpio { 9 } else { 8 };
    egui::Grid::new("relay-channels").num_columns(cols).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label(RichText::new(tr!("settings-relay-no")).weak());
        if gpio {
            ui.label(RichText::new(tr!("settings-relay-gpio")).weak());
        }
        ui.label(RichText::new(tr!("settings-relay-name")).weak());
        ui.label(RichText::new(tr!("settings-relay-job")).weak());
        ui.label(RichText::new(tr!("settings-relay-bands")).weak());
        ui.label(RichText::new(tr!("settings-relay-tx-closes")).weak());
        ui.label(RichText::new(tr!("settings-relay-lead")).weak());
        ui.label(RichText::new(tr!("settings-relay-hold")).weak());
        ui.label("");
        ui.end_row();

        let count = cfg.channels.len();
        let lines = &mut cfg.gpio_lines;
        for (i, ch) in cfg.channels.iter_mut().enumerate() {
            ui.add_enabled_ui(cfg.link.has_numbered_channels(), |ui| {
                ui.add(egui::DragValue::new(&mut ch.index).range(1..=32));
            });
            if gpio {
                // Bounds-checked above; a fresh row is filled in on the frame
                // after it is added.
                match lines.get_mut(usize::from(ch.index).saturating_sub(1)) {
                    Some(line) => {
                        ui.add(egui::DragValue::new(line).range(0..=255))
                            .on_hover_text(tr!("settings-relay-line-s-offset-chip-bcm"));
                    }
                    None => {
                        ui.label("");
                    }
                }
            }
            crate::chrome::field_sized(
                ui,
                egui::vec2(name_width, ui.spacing().interact_size.y),
                egui::TextEdit::singleline(&mut ch.label)
                    .hint_text(tr!("settings-relay-sdr-antenna")),
            );
            ComboBox::from_id_salt(("relay-role", i))
                .width(180.0)
                .selected_text(ch.role.tr())
                .show_styled(ui, |ui| {
                    for r in [
                        RelayRole::SdrAntenna,
                        RelayRole::Amplifier,
                        RelayRole::Aux,
                        RelayRole::BandDecoder,
                        RelayRole::Unused,
                    ] {
                        if r == RelayRole::BandDecoder && !band_decoder_ok && ch.role != r {
                            continue;
                        }
                        if ui.selectable_label(ch.role == r, r.tr()).clicked() {
                            ch.role = r;
                            // A new job starts on every band; the band table
                            // is chosen for it afresh, where it may be.
                            ch.band_routed = false;
                            let (lead, hold) = r.default_timing();
                            ch.lead_ms = lead;
                            ch.hold_ms = hold;
                        }
                    }
                })
                .response
                .on_hover_text(tr!("settings-relay-decides-default-timings-what-log"));
            let decoder = ch.role == RelayRole::BandDecoder;
            // The SDR's protection switches on every band or it protects
            // nothing on the bands left out of the table.
            let scoped =
                !decoder && ch.role != RelayRole::Unused && ch.role != RelayRole::SdrAntenna;
            ui.add_enabled_ui(scoped, |ui| {
                ComboBox::from_id_salt(("relay-band-scope", i))
                    .width(55.0)
                    .selected_text(if ch.uses_band_table() {
                        tr!("settings-relay-bands-table")
                    } else {
                        tr!("settings-relay-bands-all")
                    })
                    .show_styled(ui, |ui| {
                        ui.selectable_value(
                            &mut ch.band_routed,
                            false,
                            tr!("settings-relay-bands-all"),
                        );
                        ui.selectable_value(
                            &mut ch.band_routed,
                            true,
                            tr!("settings-relay-bands-table"),
                        );
                    });
            })
            .response
            .on_hover_text(tr!("settings-relay-band-scope-hint"));
            let mut high = ch.active_high;
            if ui
                .checkbox(&mut high, "")
                .on_hover_text(tr!("settings-relay-transmitting-energises-coil-off-transmitting"))
                .changed()
            {
                ch.active_high = high;
            }
            let band_decoder = ch.role == RelayRole::BandDecoder;
            ui.add(egui::DragValue::new(&mut ch.lead_ms).range(0..=200).suffix(" ms"))
                .on_hover_text(if band_decoder {
                    tr!("settings-relay-how-long-before-rf-contact")
                } else {
                    tr!("settings-relay-closed-long-before-rf-small")
                });
            ui.add(egui::DragValue::new(&mut ch.hold_ms).range(0..=2000).suffix(" ms"))
                .on_hover_text(if band_decoder {
                    tr!("settings-relay-how-long-after-rf-stops")
                } else {
                    tr!("settings-relay-opened-long-after-rf-stops")
                });
            ui.horizontal(|ui| {
                if crate::chrome::chip_accent_enabled(
                    ui,
                    !busy,
                    false,
                    &tr!("settings-relay-test"),
                    None,
                    crate::theme::CYAN(),
                    crate::theme::INK_ON_CYAN(),
                )
                .on_hover_text(if busy {
                    tr!("settings-relay-not-while-station-air")
                } else {
                    tr!("settings-relay-close-contact-half-second-so")
                })
                .clicked()
                {
                    *test = Some(ch.index);
                }
                if count > 1
                    && ui.small_button("×").on_hover_text(tr!("settings-relay-remove")).clicked()
                {
                    remove = Some(i);
                }
            });
            ui.end_row();
        }
    });
    if let Some(i) = remove {
        cfg.channels.remove(i);
    }
    ui.add_space(4.0);
    if ui.small_button(tr!("settings-relay-add-contact")).clicked() {
        let next = cfg.channels.iter().map(|c| c.index).max().unwrap_or(0).saturating_add(1);
        let (lead, hold) = RelayRole::Aux.default_timing();
        cfg.channels.push(RelayChannel {
            index: next.max(1),
            role: RelayRole::Aux,
            label: String::new(),
            active_high: true,
            lead_ms: lead,
            hold_ms: hold,
            band_routed: false,
        });
    }

    // ── the fail-safe ───────────────────────────────────────────────────────
    ui.add_space(10.0);
    egui::Grid::new("relay-timing").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
        ui.label(tr!("settings-relay-if-will-not-answer"));
        ComboBox::from_id_salt("relay-failsafe")
            .width(260.0)
            .selected_text(cfg.fail_safe.tr())
            .show_styled(ui, |ui| {
                for f in [FailSafe::RefuseTx, FailSafe::WarnOnly] {
                    if ui.selectable_label(cfg.fail_safe == f, f.tr()).clicked() {
                        cfg.fail_safe = f;
                    }
                }
            })
            .response
            .on_hover_text(tr!("settings-relay-switch-exists-protect-receiver-not"));
        ui.end_row();
    });

    // ── what it will actually do ────────────────────────────────────────────
    ui.add_space(10.0);
    ui.label(RichText::new(cfg.sequence_note()).color(crate::theme::CYAN()));
    ui.add_space(4.0);
    ui.label(RichText::new(tr!("settings-relay-order-timings-longest-lead-closes")).weak());

    relay_band_table(ui, cfg);

    // ── the transmit sense input ────────────────────────────────────────────
    ui.add_space(12.0);
    ui.label(RichText::new(tr!("settings-relay-transmit-sense-input")).strong());
    ui.add_space(4.0);
    ui.label(RichText::new(tr!("settings-relay-when-transceiver-keys-itself-own")).weak());
    ui.add_space(6.0);
    ui.add_enabled_ui(cfg.link.uses_serial_port(), |ui| {
        egui::Grid::new("relay-sense").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label(tr!("settings-relay-line"));
            ComboBox::from_id_salt("relay-sense-line")
                .width(260.0)
                .selected_text(cfg.sense.line.tr())
                .show_styled(ui, |ui| {
                    for l in [SenseLine::Off, SenseLine::Cts, SenseLine::Dsr, SenseLine::Dcd] {
                        if ui.selectable_label(cfg.sense.line == l, l.tr()).clicked() {
                            cfg.sense.line = l;
                        }
                    }
                });
            ui.end_row();

            if cfg.sense.line != SenseLine::Off {
                ui.label(tr!("settings-relay-transmitting"));
                let mut high = cfg.sense.active_high;
                if ui
                    .checkbox(&mut high, tr!("settings-relay-high-line"))
                    .on_hover_text(tr!("settings-relay-most-opto-isolated-interfaces-pull"))
                    .changed()
                {
                    cfg.sense.active_high = high;
                }
                ui.end_row();
            }
        });
    });
    if !cfg.link.uses_serial_port() {
        ui.label(RichText::new(tr!("settings-relay-needs-serial-port-handshake-lines")).weak());
    }

    // ── the two things that are not settings ────────────────────────────────
    ui.add_space(12.0);
    ui.label(
        RichText::new(tr!("settings-relay-wiring-only-fail-safe-survives")).strong().color(WARN),
    );
    ui.label(RichText::new(tr!("settings-relay-choose-tx-closes-so-de")).weak());
    ui.add_space(6.0);
    ui.label(RichText::new(tr!("settings-relay-cannot-protect-first-instant-over")).weak());

    // ── status and apply ────────────────────────────────────────────────────
    ui.add_space(10.0);
    if let Some(why) = cfg.refusal() {
        ui.label(
            RichText::new(tr!("settings-relay-not-usable", why = why.to_string())).color(WARN),
        );
    } else if let Some(e) = status.error.as_ref() {
        ui.label(RichText::new(format!("● {e}")).color(BAD));
    } else if status.configured && status.present {
        ui.label(
            RichText::new(format!(
                "● {} — {} — {}",
                status.describe,
                tr!("settings-relay-owned-by-this-radio"),
                if status.keyed {
                    tr!("settings-relay-contacts-transmit")
                } else {
                    tr!("settings-relay-receiving")
                }
            ))
            .color(GOOD),
        );
    } else if status.configured {
        ui.label(RichText::new(tr!("settings-relay-not-open")).weak());
    } else {
        ui.label(RichText::new(tr!("settings-relay-status-unknown-press-apply")).weak());
    }

    ui.add_space(8.0);
    if busy {
        ui.label(RichText::new(tr!("settings-relay-station-air-apply-will-take")).color(WARN));
        ui.add_space(4.0);
    }
    apply_button(ui, apply);
}

/// One shared table for decoder outputs and opt-in band-routed on-air roles.
fn relay_band_table(ui: &mut egui::Ui, cfg: &mut RelayConfig) {
    let routed: Vec<(u8, String)> =
        cfg.channels.iter().filter(|c| c.uses_band_table()).map(|c| (c.index, c.name())).collect();
    if routed.is_empty() {
        return;
    }
    let receive: Vec<(u8, String)> = cfg
        .channels
        .iter()
        .filter(|c| c.role == RelayRole::BandDecoder)
        .map(|c| (c.index, c.name()))
        .collect();
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(4.0);
    ui.label(
        RichText::new(tr!("settings-relay-band-decoder-outputs"))
            .size(14.0)
            .strong()
            .color(crate::theme::CYAN()),
    );
    ui.add_space(2.0);
    ui.label(RichText::new(tr!("settings-relay-one-control-word-per-band")).weak());
    ui.add_space(6.0);

    let bands: Vec<sdroxide_types::Band> = sdroxide_types::Band::ALL
        .iter()
        .copied()
        .filter(|b| *b == sdroxide_types::Band::Gen || b.edges().is_some())
        .collect();
    egui::Grid::new("relay-band-grid").num_columns(4).spacing([12.0, 4.0]).striped(true).show(
        ui,
        |ui| {
            for h in [
                tr!("settings-relay-band"),
                tr!("settings-relay-rx"),
                tr!("settings-relay-tx"),
                tr!("settings-relay-outputs-asserted"),
            ] {
                ui.label(RichText::new(h).weak().size(10.0));
            }
            ui.end_row();
            for band in bands {
                let i = cfg.band_table.iter().position(|r| r.band == band);
                let (mut rx, mut tx) = i
                    .map(|i| (cfg.band_table[i].rx_mask, cfg.band_table[i].tx_mask))
                    .unwrap_or((0, 0));
                if band == sdroxide_types::Band::Gen {
                    ui.label(tr!("settings-relay-other")).on_hover_text(tr!(
                        "settings-relay-everywhere-outside-amateur-bands-short"
                    ));
                } else {
                    ui.label(band.label());
                }
                let a = band_mask_edit(ui, ("relay-band-rx", band), &mut rx);
                let b = band_mask_edit(ui, ("relay-band-tx", band), &mut tx);
                ui.label(RichText::new(routed_channels_selected(&receive, &routed, rx, tx)).weak());
                if a || b {
                    match i {
                        Some(i) if rx == 0 && tx == 0 => {
                            cfg.band_table.remove(i);
                        }
                        Some(i) => {
                            cfg.band_table[i] =
                                sdroxide_types::RelayBandRow { band, rx_mask: rx, tx_mask: tx };
                        }
                        None => cfg.band_table.push(sdroxide_types::RelayBandRow {
                            band,
                            rx_mask: rx,
                            tx_mask: tx,
                        }),
                    }
                }
                ui.end_row();
            }
        },
    );
}

/// One control word, typed and shown as hexadecimal — see
/// `crate::app::settings::radio::oc_byte_edit`, which this mirrors for a
/// 32-bit mask rather than HPSDR's fixed seven-bit one.
fn band_mask_edit(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    word: &mut u32,
) -> bool {
    ui.push_id(id, |ui| {
        ui.add(egui::DragValue::new(word).speed(1.0).hexadecimal(2, false, true).prefix("0x"))
            .changed()
    })
    .inner
}

/// "SDR antenna, PA" for the channels a pair of words selects, named the way
/// the operator named them rather than by bit number — unlike HPSDR's fixed,
/// anonymous seven pins, here the channels are known and naming them is
/// strictly more useful than `crate::app::settings::radio::oc_pins`'s numbers.
/// TX in parentheses when it differs, so the two directions read at a glance.
fn routed_channels_selected(
    receive: &[(u8, String)],
    transmit: &[(u8, String)],
    rx: u32,
    tx: u32,
) -> String {
    let list = |contacts: &[(u8, String)], w: u32| -> String {
        let names: Vec<&str> = contacts
            .iter()
            .filter(|(index, _)| w & (1u32 << (index.clamp(&1, &32) - 1)) != 0)
            .map(|(_, name)| name.as_str())
            .collect();
        if names.is_empty() { "—".into() } else { names.join(", ") }
    };
    let rx = list(receive, rx);
    let tx = list(transmit, tx);
    if rx == tx { rx } else { tr!("settings-relay-rx-tx-words", rx = rx, tx = tx) }
}

fn apply_button(ui: &mut egui::Ui, apply: &mut bool) {
    if crate::chrome::chip_accent(
        ui,
        false,
        RichText::new(tr!("settings-relay-apply")).strong(),
        crate::theme::GREEN(),
        crate::theme::INK_ON_CYAN(),
    )
    .on_hover_text(tr!("settings-relay-persist-re-open-switch"))
    .clicked()
    {
        *apply = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_names_fit_twelve_characters_without_an_oversized_column() {
        let ctx = egui::Context::default();
        let mut cfg = RelayConfig {
            link: RelayLink::Hid,
            channels: vec![RelayChannel {
                label: "SDR_RX_GND00".into(),
                ..RelayChannel::default()
            }],
            ..RelayConfig::default()
        };
        let mut name_width = None;
        let mut column_width = None;
        for _ in 0..3 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(880.0, 900.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    settings_relay_tab(
                        ui,
                        &mut cfg,
                        true,
                        &RelayStatus::default(),
                        &[],
                        &[],
                        &mut false,
                        &mut None,
                        false,
                    );
                },
            );
            name_width = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "SDR_RX_GND00" => {
                    Some((s.clip_rect.width(), t.galley.size().x))
                }
                _ => None,
            });
            let header_x = |label: &str| {
                out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos.x),
                    _ => None,
                })
            };
            column_width = header_x(&tr!("settings-relay-job"))
                .zip(header_x(&tr!("settings-relay-name")))
                .map(|(job, name)| job - name);
            out.textures_delta.clear();
        }
        let (visible_width, text_width) = name_width.expect("contact name must be rendered");
        assert!(visible_width >= text_width, "twelve-character name is clipped");
        let column_width = column_width.expect("column headers must be rendered");
        assert!(column_width >= text_width + 8.0, "name column lacks padding");
        assert!(column_width <= text_width + 30.0, "name column is unnecessarily wide");
    }

    #[test]
    fn routing_table_includes_opted_in_ptt_contacts_without_claiming_rx_keying() {
        let ctx = egui::Context::default();
        let mut cfg = RelayConfig {
            channels: vec![RelayChannel {
                index: 3,
                role: RelayRole::Amplifier,
                label: "20 m PA".into(),
                ..RelayChannel::default()
            }],
            band_table: vec![sdroxide_types::RelayBandRow {
                band: sdroxide_types::Band::M20,
                rx_mask: 0b100,
                tx_mask: 0b100,
            }],
            ..RelayConfig::default()
        };
        let draw = |cfg: &mut RelayConfig| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| relay_band_table(ui, cfg));
            let labels: Vec<String> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            out.textures_delta.clear();
            labels
        };
        assert!(draw(&mut cfg).is_empty(), "all-band contacts must not enable the table");
        cfg.channels[0].band_routed = true;
        let labels = draw(&mut cfg);
        assert!(labels.contains(&tr!("settings-relay-band-decoder-outputs")));
        assert!(labels.contains(&tr!("settings-relay-rx-tx-words", rx = "—", tx = "20 m PA")));

        cfg.channels[0].role = RelayRole::BandDecoder;
        cfg.channels[0].band_routed = false;
        assert!(
            draw(&mut cfg).contains(&"20 m PA".into()),
            "legacy decoder still follows both words"
        );
    }
}
