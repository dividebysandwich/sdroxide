//! The ISM window: what the licence-exempt bands around you are saying.
//!
//! One row per device rather than per transmission — see
//! [`sdroxide_types::IsmReport`] for why — with the channels the decoder is
//! listening on above them, because an empty list has two very different causes
//! and only one of them is "there is nothing here".
//!
//! With PER BURST on, the list is a device hunter's book: the devices a decoder
//! named, then the putative ones the receive ledger inferred from bursts
//! nothing could read (`P7`). A row unfolds into what that sender said — where
//! and how it keys, its bits, which published decoders its timing fits, and its
//! last bursts — so the bursts themselves need no list of their own.

use crate::i18n::{Tr, tr};
use eframe::egui::{self, RichText};
use sdroxide_types::{Command, IsmBurst, IsmFamily, IsmReport, IsmSettings, IsmSource, Mode, Vfo};

use crate::app::SdroxideApp;
use crate::app::panels::widgets::{row_cell, sort_head_cell};
use crate::app::util::fmt_age;
use crate::theme::ThemedScroll;

/// How the device list is ordered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::app) enum IsmSort {
    /// Most recently heard first. What you want while watching a band.
    #[default]
    Heard,
    /// Most frequently heard first. What you want when identifying what is
    /// permanently nearby as against what walked past once.
    Count,
    Signal,
    Frequency,
    /// Putative devices by how well a published decoder fits them.
    Fit,
}

/// Least tall a device row may be. Rows grow past it: the readings column wraps,
/// and a weather station with eight readings needs two or three lines at any
/// window width somebody would actually use.
const ROW_H: f32 = 19.0;

/// Column widths, in the order they are drawn.
///
/// Every one of these is a hard clip — the labels are built with `.truncate()`,
/// so a long model name ends in an ellipsis instead of being painted across the
/// device id next to it.
const W_AGE: f32 = 30.0;
const W_FREQ: f32 = 62.0;
const W_KIND: f32 = 132.0;
const W_DEVICE: f32 = 78.0;
const W_SNR: f32 = 36.0;
const W_COUNT: f32 = 32.0;
const COL_GAP: f32 = 5.0;

/// Below this the signal columns are dropped rather than squeezing the readings.
const NARROW_W: f32 = 560.0;

/// Bursts the window keeps per source: enough to see a sender's rhythm and its
/// last frames. The book keeps every source regardless.
pub(in crate::app) const MSGS_PER_SOURCE: usize = 40;

/// Sources the window keeps, as many as the engine's book holds.
const ISM_SOURCES_MAX: usize = 2000;
/// How long a putative source keeps its waterfall label without being heard.
const UNKNOWN_LABEL_MS: i64 = 600_000;
/// Bit rows shown in an unfolded row.
const BIT_ROWS_SHOWN: usize = 4;
/// Message column width (burst length).
const W_MS: f32 = 44.0;

/// What a click inside the list asks for, staged out of the closures that
/// borrow `self`.
enum Act {
    Tune(f64),
    AddFlex(String),
}

impl SdroxideApp {
    pub(in crate::app) fn ism_window(&mut self, ctx: &egui::Context, cmds: &mut Vec<Command>) {
        if !self.show_ism {
            return;
        }
        let mut open = self.show_ism;
        // Edited in place and sent whole on any change, as the skimmer's and the
        // scanner's are; the engine persists it and echoes it back, so there is
        // no apply step to get wrong.
        let mut cfg = self.state.ism;
        let tool_title = tr!("ism-ism-devices");
        let mut tool_st = self.take_tool_state("Ism");
        let tool_child = crate::app::undocked::ChildWindow::own(self);
        crate::app::undocked::tool_window(
            ctx,
            // Wide enough that a full weather station's readings fold onto two
            // lines rather than five. It is resizable either way.
            crate::app::undocked::ToolWindow::new("Ism", &tool_title, [760.0, 0.0]),
            &mut tool_st,
            tool_child,
            &mut open,
            |ui| self.ism_body(ui, &mut cfg, cmds),
        );
        self.put_tool_state("Ism", tool_st);
        if cfg != self.state.ism {
            cmds.push(Command::SetIsmConfig(cfg));
        }
        self.show_ism = open;
    }

    /// The page, in the order the questions come: what do I want (decode, and
    /// every burst?), where (band), what has been heard (the book), and only
    /// then the decoder's own workings, folded away.
    fn ism_body(&mut self, ui: &mut egui::Ui, cfg: &mut IsmSettings, cmds: &mut Vec<Command>) {
        // Matching the skimmer popup: a radio whose capabilities have not
        // arrived yet is assumed wideband, so the controls are live from the
        // first frame rather than greyed until the first state message.
        let wideband = self.caps.as_ref().is_none_or(|c| !c.audio_mode);

        // What the operator wants: decode, and whether every burst is found and
        // filed — not only the ones a decoder reads.
        ui.horizontal(|ui| {
            let run = crate::chrome::chip_enabled(ui, wideband, cfg.enabled, &tr!("ism-decoding"));
            if run.clicked() {
                cfg.enabled = !cfg.enabled;
            }
            if !wideband {
                run.on_hover_text(tr!("ism-needs-wideband-iq-source-cat"));
            }

            let every = crate::chrome::chip_enabled(
                ui,
                wideband && cfg.enabled,
                cfg.rtl433.per_burst,
                &tr!("ism-per-burst"),
            );
            if every.clicked() {
                cfg.rtl433.per_burst = !cfg.rtl433.per_burst;
            }
            every.on_hover_text(tr!("ism-per-burst-hover"));

            ui.add_space(6.0);
            ui.label(RichText::new(tr!("ism-min-snr")).size(10.0).color(crate::theme::CYAN_DIM()));
            let (lo, hi) = sdroxide_types::RTL433_BURST_SNR_RANGE_DB;
            ui.add_enabled(
                wideband && cfg.enabled && cfg.rtl433.per_burst,
                egui::DragValue::new(&mut cfg.rtl433.burst_snr_db)
                    .range(lo..=hi)
                    .suffix(" dB")
                    .speed(0.2),
            )
            .on_hover_text(tr!("ism-min-snr-hover"));
        });

        ui.add_space(4.0);
        self.ism_bands(ui, cfg, cmds, wideband);

        ui.add_space(4.0);
        self.ism_book_line(ui, cmds);

        ui.add_space(4.0);
        egui::CollapsingHeader::new(
            RichText::new(tr!("ism-decoders-section")).size(10.5).color(crate::theme::CYAN_DIM()),
        )
        .id_salt("ism-decoders-section")
        .default_open(false)
        .show(ui, |ui| {
            // The native decoders' families and their squelch: what they read
            // is filed in the same book, so these only choose which of
            // sdroxide's own decoders run beside rtl_433.
            ui.horizontal_wrapped(|ui| {
                for f in IsmFamily::ALL {
                    let usable = wideband && f.implemented();
                    let chip =
                        crate::chrome::chip_enabled(ui, usable, cfg.family_enabled(f), &f.tr());
                    if chip.clicked() {
                        let on = cfg.family_enabled(f);
                        cfg.set_family(f, !on);
                    }
                    // A family with nothing behind it yet says so rather than
                    // looking like a switch that does not work.
                    chip.on_hover_text(if f.implemented() {
                        f.hint().to_string()
                    } else {
                        tr!("ism-not-decoded-yet", hint = f.hint())
                    });
                }
                ui.add_space(6.0);
                ui.label(RichText::new("sql").size(10.0).color(crate::theme::CYAN_DIM()));
                ui.add_enabled(
                    wideband,
                    egui::DragValue::new(&mut cfg.threshold_db)
                        .range(6..=30)
                        .suffix(" dB")
                        .speed(0.2),
                )
                .on_hover_text(tr!("ism-how-far-burst-must-stand"));
            });
            ui.add_space(4.0);
            self.ism_channels(ui);
            self.ism_rtl433(ui, cmds);
        });

        ui.add_space(4.0);
        ui.separator();
        self.ism_view_row(ui);
        ui.add_space(2.0);
        self.ism_list(ui, cmds);
    }

    /// The book's line: since when, what was heard, how much of it was read,
    /// and the one control that empties it.
    fn ism_book_line(&self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let Some(rt) = self.ism_status.as_ref().and_then(|s| s.rtl433.as_ref()) else { return };
        let l = &rt.ledger;
        ui.horizontal_wrapped(|ui| {
            // Not listening at all says why, here where the book is read —
            // "book empty" over a lane that never started looked like a quiet
            // band (the 868 MHz band selected, the radio on 433 MHz).
            if !rt.running
                && let Some(why) = &rt.unavailable
            {
                ui.label(
                    RichText::new(tr!("ism-book-not-listening", why = why.clone()))
                        .size(10.0)
                        .color(crate::theme::YELLOW()),
                );
            }
            let text = if l.started_ms == 0 {
                tr!("ism-book-empty")
            } else {
                tr!(
                    "ism-ledger-counts",
                    since = local_hhmm(l.started_ms / 1000),
                    seen = l.seen,
                    decoded = l.decoded,
                    sources = l.sources,
                    identified = l.identified,
                    load = format!("{:.0}", l.load * 100.0)
                )
            };
            ui.label(RichText::new(text).size(10.0).color(crate::theme::CYAN_DIM()))
                .on_hover_text(tr!("ism-ledger-counts-hover"));
            if l.skipped > 0 {
                ui.label(
                    RichText::new(tr!("ism-ledger-skipped", skipped = l.skipped))
                        .size(10.0)
                        .color(crate::theme::YELLOW()),
                );
            }
            if crate::chrome::chip(ui, false, tr!("ism-book-clear"))
                .on_hover_text(tr!("ism-book-clear-hover"))
                .clicked()
            {
                cmds.push(Command::ClearIsmBook);
            }
        });
    }

    /// Fold a status into the window: the status itself, and the ledger's
    /// sources and bursts it carries as deltas.
    pub(in crate::app) fn on_ism_status(&mut self, mut st: sdroxide_types::IsmStatus) {
        if let Some(rt) = st.rtl433.as_mut() {
            let l = &mut rt.ledger;
            // The operator cleared the book (the only thing that empties it):
            // the copy here goes too, and the numbering starts again at 1.
            if self.ism_book_epoch != Some(l.epoch) {
                if self.ism_book_epoch.is_some() {
                    self.ism_sources.clear();
                    self.ism_msgs.clear();
                    self.ism_open.clear();
                }
                self.ism_book_epoch = Some(l.epoch);
            }
            for src in std::mem::take(&mut l.changed) {
                self.ism_sources.insert(src.id, src);
            }
            // The engine keeps this many and drops the one heard from longest
            // ago; so does the copy here, or a week on a busy band would grow
            // it (and the overlay that walks it every frame) without end.
            while self.ism_sources.len() > ISM_SOURCES_MAX {
                let Some(oldest) =
                    self.ism_sources.values().min_by_key(|s| s.last_ms).map(|s| s.id)
                else {
                    break;
                };
                self.ism_sources.remove(&oldest);
                self.ism_msgs.remove(&oldest);
            }
            for b in std::mem::take(&mut l.new) {
                // Skipped over the time budget: counted, but not told apart.
                if b.source == 0 {
                    continue;
                }
                let q = self.ism_msgs.entry(b.source).or_default();
                q.push_front(b);
                q.truncate(MSGS_PER_SOURCE);
            }
        }
        self.ism_status = Some(st);
    }

    /// Which band the decoder is on, and how wide a window it gets. One button
    /// each, and pressing a band goes there.
    ///
    /// This is the *only* set of tuning buttons in the window. There used to be
    /// two — a "TUNE 868.881 MHz" for the native channel plan and a separate
    /// TUNE beside each rtl_433 band — which is two answers to one question. The
    /// bands are hundreds of megahertz apart, so choosing one is choosing where
    /// the radio points; both sets of decoders then work on whatever that window
    /// contains.
    fn ism_bands(
        &self,
        ui: &mut egui::Ui,
        cfg: &mut IsmSettings,
        cmds: &mut Vec<Command>,
        wideband: bool,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("band").size(10.0).color(crate::theme::CYAN_DIM()));
            for (bit, label, center_hz) in sdroxide_types::RTL433_BAND_LABELS {
                let selected = cfg.rtl433.band_enabled(bit);
                let chip = crate::chrome::chip_enabled(ui, wideband, selected, label);
                if chip.clicked() {
                    cfg.rtl433.bands = bit;
                    // Selecting a band the receiver cannot hear would only swap
                    // one "outside the window" row for another, so go there —
                    // and go there by the *window*, not by the dial. On a
                    // zero-IF front end the LO sits a quarter-span above the
                    // dial and the window follows the LO, so a dial on the band
                    // centre puts the window a quarter-span above it (#310).
                    cmds.push(Command::TuneWidebandTo(center_hz));
                }
                chip.on_hover_text(tr!("ism-listen-tunes-radio-there-one", value = label));
            }
        });

        // With every burst found and cut to its own width, the window's width
        // costs no sensitivity, so it is chosen here — as wide as the receiver
        // allows — and only said, not offered.
        if cfg.rtl433.per_burst {
            let rate = self.ism_status.as_ref().and_then(|s| s.rtl433.as_ref()).map(|r| r.rate_hz);
            if let Some(rate) = rate.filter(|r| *r > 0.0) {
                ui.label(
                    RichText::new(tr!("ism-window-auto", khz = format!("{:.0}", rate / 1e3)))
                        .size(10.0)
                        .color(crate::theme::CYAN_DIM()),
                )
                .on_hover_text(tr!("ism-window-auto-hover"));
            }
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("bw").size(10.0).color(crate::theme::CYAN_DIM()));
            for (hz, label) in sdroxide_types::RTL433_BANDWIDTHS {
                let selected = cfg.rtl433.bandwidth_hz == hz;
                let chip = crate::chrome::chip_enabled(ui, wideband, selected, label);
                if chip.clicked() {
                    cfg.rtl433.bandwidth_hz = hz;
                }
                chip.on_hover_text(if hz == sdroxide_types::RTL433_BANDWIDTH_AUTO {
                    tr!("ism-give-each-band-width-normally").to_string()
                } else {
                    tr!("ism-watch-hz-around-band-centre", value = label)
                });
            }
        });
    }

    /// What the embedded rtl_433 is doing, as one row under the channel list.
    ///
    /// No section and no switch of its own: it is compiled in or it is not, and
    /// when it is it decodes whatever band the buttons above chose. Anything it
    /// needs to say about *where* it is listening is already said by those
    /// buttons and by the channel rows, so all that is left here is how it is
    /// getting on.
    fn ism_rtl433(&self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let Some(rt) = self.ism_status.as_ref().and_then(|s| s.rtl433.as_ref()) else { return };

        // Its own lamp row, in the same shape as the channels above it, so the
        // two lanes read as one list of "who is listening where".
        ui.horizontal(|ui| {
            Self::ism_lamp(ui, rt.running);
            let live = rt.bands.iter().find(|b| b.live);
            let freq =
                live.map(|b| format!("{:.3}", b.freq_hz / 1e6)).unwrap_or_else(|| "—".into());
            ui.label(RichText::new(freq).size(11.0).monospace().color(if rt.running {
                crate::theme::TEXT()
            } else {
                crate::theme::CYAN_DIM()
            }));
            let tail = match (&rt.unavailable, live) {
                (Some(why), _) => tr!("ism-rtl-433", why = why),
                // The width as well as the place: the operator chooses it now,
                // and what the downconverter settles on is a whole-number
                // division of the receiver's stream rather than the round figure
                // that was asked for.
                (None, Some(b)) => {
                    tr!(
                        "ism-rtl-433-khz",
                        value = b.label,
                        khz = format!("{:.0}", rt.rate_hz / 1e3)
                    )
                }
                (None, None) => "rtl_433".to_string(),
            };
            ui.label(RichText::new(tail).size(10.5).color(crate::theme::CYAN_DIM()))
                .on_hover_text(tr!("ism-several-hundred-more-device-decoders"));
        });

        ui.add_space(3.0);
        ui.horizontal(|ui| {
            if rt.running {
                let flex = if rt.flex == 1 {
                    tr!("ism-t-1-your-own").to_string()
                } else {
                    tr!("ism-your-own", flex = rt.flex)
                };
                ui.label(
                    RichText::new(tr!(
                        "ism-decoders-decoded",
                        decoders = rt.decoders,
                        flex = flex,
                        decodes = rt.decodes
                    ))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
                )
                .on_hover_text(tr!("ism-device-decoders-registered-how-many"));
                ui.add_space(6.0);
            }
            // The operator's decoder file is edited outside sdroxide, so nothing
            // notices it changed until asked — the same reason the band plan has
            // a reload button.
            if crate::chrome::chip(ui, false, tr!("ism-reload-decoders"))
                .on_hover_text(tr!("ism-re-read-rtl433-flex-conf"))
                .clicked()
            {
                cmds.push(Command::ReloadIsmDecoders);
            }
        });

        // Which of sdroxide's own decoders have stood down, so a Bresser row
        // changing its protocol name is explained rather than mysterious.
        if !rt.superseded.is_empty() {
            let names: Vec<String> = rt.superseded.iter().map(|p| p.tr()).collect();
            ui.label(
                RichText::new(tr!("ism-handled-rtl-433", names = names.join(", ")))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
            )
            .on_hover_text(tr!("ism-rtl-433-knows-more-variants"));
        }

        for e in &rt.errors {
            ui.label(
                RichText::new(tr!("ism-flex", error = e.to_string()))
                    .size(10.0)
                    .color(crate::theme::YELLOW()),
            )
            .on_hover_text(tr!("ism-decoder-your-rtl433-flex-conf"));
        }
    }

    /// The filled or hollow lamp that starts a status row.
    ///
    /// Painted rather than written: a filled-circle glyph is not in the bundled
    /// font's fallback chain, so `●` comes out as an empty box — and next to the
    /// hollow `○` of an idle row that reads as the wrong state rather than as a
    /// missing glyph.
    fn ism_lamp(ui: &mut egui::Ui, live: bool) {
        let colour = if live { crate::theme::GREEN() } else { crate::theme::CYAN_DIM() };
        let (lamp, _) = ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
        if live {
            ui.painter().circle_filled(lamp.center(), 3.5, colour);
        } else {
            ui.painter().circle_stroke(lamp.center(), 3.5, egui::Stroke::new(1.0, colour));
        }
    }

    /// Where the decoder is listening, and why it is not where it is not.
    fn ism_channels(&self, ui: &mut egui::Ui) {
        let Some(st) = &self.ism_status else {
            ui.label(
                RichText::new(tr!("ism-waiting-decoder"))
                    .size(11.0)
                    .color(crate::theme::CYAN_DIM()),
            );
            return;
        };

        if let Some(why) = &st.unavailable {
            ui.label(RichText::new(why).size(11.0).color(crate::theme::YELLOW()));
            // Which window, exactly. The decoder's window sits on the *hardware
            // centre*, not the VFO, and on a wide front end those are routinely
            // far apart — so "nothing is inside the window" reads as plainly
            // wrong next to a dial showing 868.88 MHz until the window it means
            // is on screen too.
            if st.window_rate_hz > 0.0 {
                ui.label(
                    RichText::new(tr!(
                        "ism-window-mhz-mhz-wide",
                        mhz = format!("{:.3}", st.window_center_hz / 1e6),
                        e62 = format!("{:.3}", st.window_rate_hz / 1e6)
                    ))
                    .size(10.5)
                    .color(crate::theme::CYAN_DIM()),
                )
                .on_hover_text(tr!("ism-where-decoder-actually-listening-follows"));
            }
            // No TUNE button here. The band buttons above are the one place
            // this window offers to move the radio, and a second control for
            // the same job — differing only in which decoder lane it suited —
            // is two answers to one question.
            ui.add_space(4.0);
        }

        for c in &st.channels {
            ui.horizontal(|ui| {
                Self::ism_lamp(ui, c.live);
                ui.label(
                    RichText::new(format!("{:.3}", c.freq_hz / 1e6)).size(11.0).monospace().color(
                        if c.live { crate::theme::TEXT() } else { crate::theme::CYAN_DIM() },
                    ),
                );
                let tail = match &c.reason {
                    Some(r) => format!("{}  —  {r}", c.label),
                    None => c.label.clone(),
                };
                ui.label(RichText::new(tail).size(10.5).color(crate::theme::CYAN_DIM()));
            });
        }

        // What the gate is seeing, which is the difference between "quiet band"
        // and "busy band full of things we cannot read yet" — and, when it is
        // zero, between those and "not actually listening". Shown whenever a
        // channel is live, including at zero: hiding it then makes a decoder that
        // has heard nothing look the same as one that is not running.
        if st.channels.iter().any(|c| c.live) {
            ui.add_space(3.0);
            ui.label(
                RichText::new(tr!("ism-bursts-decoded", bursts = st.bursts, decodes = st.decodes))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
            )
            .on_hover_text(tr!("ism-transmissions-gate-opened-how-many"));
        }
    }

    /// What the list and the waterfall show, a row of its own: the devices a
    /// decoder named, the putative ones with a readable keying, and the
    /// putative ones without — each with how many there are. Counted as
    /// devices, not sources: a group of linked sources is one.
    fn ism_view_row(&mut self, ui: &mut egui::Ui) {
        let (putative, unread) = self.ism_putative_counts();
        let known = self.ism_reports.len();
        // Wraps: three chips with their counts do not fit a phone in one line.
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(tr!("ism-labels")).size(10.0).color(crate::theme::CYAN_DIM()));
            if crate::chrome::chip(ui, self.ism_show_known, tr!("ism-labels-known", n = known))
                .on_hover_text(tr!("ism-labels-known-hover"))
                .clicked()
            {
                self.ism_show_known = !self.ism_show_known;
            }
            if crate::chrome::chip(ui, self.ism_show_unknown, tr!("ism-show-unknown", n = putative))
                .on_hover_text(tr!("ism-show-unknown-hover"))
                .clicked()
            {
                self.ism_show_unknown = !self.ism_show_unknown;
            }
            // Bursts whose keying could not be read say nothing about what sent
            // them beyond where and how loud: out of the way unless asked for.
            if crate::chrome::chip(ui, self.ism_show_unread, tr!("ism-show-unread", n = unread))
                .on_hover_text(tr!("ism-show-unread-hover"))
                .clicked()
            {
                self.ism_show_unread = !self.ism_show_unread;
            }
            ui.label(
                RichText::new(tr!("ism-devices", ism_reports = known + putative + unread))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
            );
        });
    }

    /// Putative devices — groups of linked sources, by the source that speaks
    /// for each — with a readable keying, and without.
    fn ism_putative_counts(&self) -> (usize, usize) {
        let primaries: Vec<&IsmSource> =
            self.ism_putative().into_iter().filter(|s| self.ism_primary(s) == s.id).collect();
        let unread = primaries.iter().filter(|s| s.modulation.is_empty()).count();
        (primaries.len() - unread, unread)
    }

    /// Whether a putative source is listed and labelled, by the two chips.
    fn ism_putative_shown(&self, s: &IsmSource) -> bool {
        if s.modulation.is_empty() { self.ism_show_unread } else { self.ism_show_unknown }
    }

    /// The book's sources that have no device-table row: the putative ones,
    /// and any a decoder named that the table does not hold.
    fn ism_putative(&self) -> Vec<&IsmSource> {
        self.ism_sources
            .values()
            .filter(|s| s.device_id.is_none_or(|d| !self.ism_reports.iter().any(|r| r.id == d)))
            .collect()
    }

    /// Every source linked with `id`, directly or through another, `id`
    /// included: one device seen as several (two frequencies, two frame types).
    fn ism_group(&self, id: u32) -> Vec<&IsmSource> {
        let mut seen = vec![id];
        let mut i = 0;
        while i < seen.len() {
            if let Some(s) = self.ism_sources.get(&seen[i]) {
                for &l in &s.linked {
                    if !seen.contains(&l) {
                        seen.push(l);
                    }
                }
            }
            i += 1;
        }
        seen.iter().filter_map(|i| self.ism_sources.get(i)).collect()
    }

    /// The source that speaks for `s`'s group in the list: the one a decoder
    /// named, else the lowest number.
    fn ism_primary(&self, s: &IsmSource) -> u32 {
        let g = self.ism_group(s.id);
        g.iter()
            .find(|m| m.device_id.is_some())
            .or_else(|| g.iter().min_by_key(|m| m.id))
            .map_or(s.id, |m| m.id)
    }

    /// The cadence of a device-table row, from the source it is filed as.
    pub(in crate::app) fn ism_cadence_of_device(&self, device_id: u64) -> f32 {
        self.ism_sources
            .values()
            .find(|s| s.device_id == Some(device_id))
            .map_or(0.0, |s| s.cadence_s)
    }

    /// One grey waterfall label per putative source heard in the last ten
    /// minutes, at its frequency, with how often it has been heard.
    pub(in crate::app) fn ism_unknown_labels(
        &self,
    ) -> Vec<crate::widgets::spectrum_view::IsmLabel> {
        let now_ms = crate::time::now_unix() * 1000;
        self.ism_putative()
            .into_iter()
            .filter(|s| now_ms - s.last_ms < UNKNOWN_LABEL_MS)
            .filter(|s| self.ism_putative_shown(s))
            .map(|s| crate::widgets::spectrum_view::IsmLabel {
                freq_hz: s.freq_hz,
                text: with_cadence(
                    if s.modulation.is_empty() {
                        tr!("ism-unknown-label", name = s.name(), n = s.count)
                    } else {
                        tr!(
                            "ism-unknown-label-keyed",
                            name = s.name(),
                            n = s.count,
                            keying = s.modulation.clone()
                        )
                    },
                    s.cadence_s,
                ),
                encrypted: false,
                unknown: true,
            })
            .collect()
    }

    /// The devices: first the ones a decoder named, then the putative ones.
    /// A click unfolds a row into what that sender said.
    fn ism_list(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        // A group of linked sources is one row, under the source that speaks
        // for it; the others are listed inside it.
        let putative: Vec<&IsmSource> = self
            .ism_putative()
            .into_iter()
            .filter(|s| self.ism_putative_shown(s))
            .filter(|s| self.ism_primary(s) == s.id)
            .collect();
        if self.ism_reports.is_empty() && putative.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new(tr!("ism-nothing-heard-yet"))
                    .size(11.0)
                    .color(crate::theme::CYAN_DIM()),
            );
            return;
        }

        let mut order: Vec<&IsmReport> = self.ism_reports.iter().collect();
        let mut sources = putative;
        let desc = self.ism_sort_desc;
        match self.ism_sort {
            IsmSort::Heard => {
                order.sort_by_key(|r| r.last_at);
                sources.sort_by_key(|s| s.last_ms);
            }
            IsmSort::Count => {
                order.sort_by_key(|r| r.count);
                sources.sort_by_key(|s| s.count);
            }
            IsmSort::Signal => {
                order.sort_by_key(|r| r.snr_db);
                sources.sort_by(|a, b| a.snr_max_db.total_cmp(&b.snr_max_db));
            }
            IsmSort::Frequency => {
                order.sort_by(|a, b| a.freq_hz.total_cmp(&b.freq_hz));
                sources.sort_by(|a, b| a.freq_hz.total_cmp(&b.freq_hz));
            }
            // The putative ones a published decoder fits, closest fit first;
            // then those with a readable keying; then the rest. Devices that
            // decoded have nothing to fit and stay newest first.
            IsmSort::Fit => {
                order.sort_by_key(|r| std::cmp::Reverse(r.last_at));
                sources.sort_by(|a, b| fit_key(a).total_cmp(&fit_key(b)));
            }
        }
        if desc && self.ism_sort != IsmSort::Fit {
            order.reverse();
            sources.reverse();
        }

        // Not `SystemTime::now()`: that panics in the browser build (#601).
        let now = crate::time::now_unix();

        // Staged out of the closure: it borrows `self` and cannot also push
        // commands through `cmds` or fold rows.
        let mut toggle: Option<String> = None;
        let mut act: Option<Act> = None;
        let narrow = ui.available_width() < NARROW_W;
        let mut sort = self.ism_sort;
        let mut sort_desc = self.ism_sort_desc;
        ism_header(ui, narrow, &mut sort, &mut sort_desc);
        egui::ScrollArea::vertical()
            .id_salt("ism-devices")
            .max_height(ui.available_height())
            .auto_shrink([false, false])
            .show_themed(ui, |ui| {
                for r in order.into_iter().filter(|_| self.ism_show_known) {
                    let key = format!("d{}", r.id);
                    let open = self.ism_open.contains(&key);
                    if ism_row(ui, r, now, narrow, open).clicked() {
                        toggle = Some(key);
                    }
                    if open {
                        let src = self.ism_sources.values().find(|s| s.device_id == Some(r.id));
                        unfolded(ui, |ui| {
                            if !r.raw_hex.is_empty() {
                                ui.add(egui::Label::new(mono(&r.raw_hex)).wrap());
                            }
                            match src {
                                Some(s) => {
                                    self.linked_lines(ui, s);
                                    source_body(ui, s, self.ism_msgs.get(&s.id), now, &mut act)
                                }
                                None => {
                                    if ui.small_button(tr!("ism-src-tune")).clicked() {
                                        act = Some(Act::Tune(r.freq_hz));
                                    }
                                }
                            }
                        });
                    }
                }
                if !sources.is_empty() && self.ism_show_known && !self.ism_reports.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(tr!("ism-putative-heading"))
                            .size(10.0)
                            .color(crate::theme::CYAN_DIM()),
                    )
                    .on_hover_text(tr!("ism-putative-heading-hover"));
                }
                for s in sources {
                    let key = format!("s{}", s.id);
                    let open = self.ism_open.contains(&key);
                    let members = self.ism_group(s.id).len() - 1;
                    if source_row(ui, s, now, narrow, open, members).clicked() {
                        toggle = Some(key);
                    }
                    if open {
                        unfolded(ui, |ui| {
                            self.linked_lines(ui, s);
                            source_body(ui, s, self.ism_msgs.get(&s.id), now, &mut act)
                        });
                    }
                }
            });
        self.ism_sort = sort;
        self.ism_sort_desc = sort_desc;

        if let Some(k) = toggle
            && !self.ism_open.remove(&k)
        {
            self.ism_open.insert(k);
        }
        match act {
            // These are bursts, not something to listen to: tuning to one puts
            // it under the cursor so the operator can watch it on the
            // waterfall. NFM is the widest ordinary mode, which is as close as
            // the receiver gets to the right shape.
            Some(Act::Tune(hz)) => {
                cmds.push(Command::SetVfo { vfo: Vfo::A, hz });
                cmds.push(Command::SetMode { rx: sdroxide_types::RxId::Main, mode: Mode::Nfm });
            }
            // The suggestion goes into rtl433_flex.conf and the decoders reload
            // on it.
            Some(Act::AddFlex(spec)) => cmds.push(Command::AddIsmFlexDecoder(spec)),
            None => {}
        }
    }
}

impl SdroxideApp {
    /// The other sources of `s`'s device, one line each: where, how strong,
    /// how keyed, and how often it was heard.
    fn linked_lines(&self, ui: &mut egui::Ui, s: &IsmSource) {
        for m in self.ism_group(s.id).into_iter().filter(|m| m.id != s.id) {
            ui.label(small(tr!(
                "ism-src-linked",
                name = m.name(),
                mhz = format!("{:.4}", m.freq_hz / 1e6),
                khz = format!("{:.1}", m.width_hz / 1e3),
                snr = format!("{:.0}", m.snr_max_db),
                keying = if m.keying.is_empty() { "—".to_string() } else { m.keying.clone() },
                n = m.count
            )))
            .on_hover_text(tr!("ism-src-linked-hover"));
        }
    }
}

/// The label with the cadence after it when there is one.
fn with_cadence(text: String, cadence_s: f32) -> String {
    if cadence_s > 0.0 { format!("{text} · {}", fmt_cadence(cadence_s)) } else { text }
}

/// `every 57 s`, `every 2.0 min`.
pub(in crate::app) fn fmt_cadence(s: f32) -> String {
    let t = if s < 90.0 { format!("{s:.0} s") } else { format!("{:.1} min", s / 60.0) };
    tr!("ism-cadence", t = t)
}

/// Sort key for [`IsmSort::Fit`], smaller is better: the best candidate's
/// distance in percent, else 1000 for a readable keying, else 2000.
fn fit_key(s: &IsmSource) -> f32 {
    match s.candidates.first() {
        Some(c) => c.off_pct,
        None if !s.modulation.is_empty() => 1000.0,
        None => 2000.0,
    }
}

/// `17:42`, local time, for the book's start.
fn local_hhmm(unix: i64) -> String {
    let t = (unix + crate::time::local_offset_at(unix)).rem_euclid(86_400);
    format!("{:02}:{:02}", t / 3600, t / 60 % 60)
}

fn mono(text: &str) -> RichText {
    RichText::new(text).size(10.5).monospace().color(crate::theme::TEXT())
}

fn small(text: String) -> RichText {
    RichText::new(text).size(10.5).color(crate::theme::CYAN_DIM())
}

/// The indented block under an unfolded row.
fn unfolded(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().inner_margin(egui::Margin { left: 22, right: 6, top: 2, bottom: 6 }).show(
        ui,
        |ui| {
            ui.set_min_width(ui.available_width());
            body(ui);
        },
    );
}

/// What a source said: where and how it sends, its bits, what it could be, and
/// its last bursts.
fn source_body(
    ui: &mut egui::Ui,
    s: &IsmSource,
    msgs: Option<&std::collections::VecDeque<IsmBurst>>,
    now: i64,
    act: &mut Option<Act>,
) {
    ui.label(small(tr!(
        "ism-src-where",
        mhz = format!("{:.4}", s.freq_hz / 1e6),
        lo = format!("{:+.1}", (s.freq_min_hz - s.freq_hz) / 1e3),
        hi = format!("{:+.1}", (s.freq_max_hz - s.freq_hz) / 1e3),
        khz = format!("{:.1}", s.width_hz / 1e3),
        snr_lo = format!("{:.0}", s.snr_min_db),
        snr_hi = format!("{:.0}", s.snr_max_db),
        n = s.count,
        decoded = s.decoded,
        first = fmt_age((now - s.first_ms / 1000).max(0))
    )));
    if s.transmissions > 1 {
        let tx = tr!("ism-src-transmissions", n = s.transmissions);
        let line = if s.cadence_s > 0.0 {
            let c =
                tr!("ism-src-cadence-agree", cadence = fmt_cadence(s.cadence_s), n = s.cadence_n);
            format!("{tx} · {c}")
        } else {
            format!("{tx} · {}", tr!("ism-src-no-cadence"))
        };
        ui.label(small(line)).on_hover_text(tr!("ism-src-cadence-hover"));
    }
    if s.keying.is_empty() {
        ui.label(small(tr!("ism-keying-unread")));
    } else {
        ui.label(small(tr!("ism-src-keying", keying = s.keying.clone())));
        for row in s.bits.iter().take(BIT_ROWS_SHOWN) {
            ui.add(egui::Label::new(mono(row)).wrap());
        }
        if s.bits.len() > BIT_ROWS_SHOWN {
            ui.label(small(tr!("ism-src-more-rows", n = s.bits.len() - BIT_ROWS_SHOWN)));
        }
    }
    if !s.candidates.is_empty() {
        ui.add_space(2.0);
        ui.label(small(tr!("ism-src-could-be"))).on_hover_text(tr!("ism-src-could-be-hover"));
        for c in &s.candidates {
            let mut line =
                format!("  {} · {} · {} · ±{:.0} %", c.name, c.timing, c.origin, c.off_pct);
            if c.off_by_default {
                line.push_str(&format!(" · {}", tr!("ism-src-off-by-default")));
            }
            ui.add(
                egui::Label::new(RichText::new(line).size(10.5).color(crate::theme::TEXT())).wrap(),
            );
        }
    }
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        if ui.small_button(tr!("ism-src-tune")).clicked() {
            *act = Some(Act::Tune(s.freq_hz));
        }
        // A sender nothing decodes, with a keying that could be read, can
        // become a decoder: the suggestion is a guess read off its bursts.
        if s.device_id.is_none() && !s.flex.is_empty() {
            if ui
                .small_button(tr!("ism-ledger-make-decoder"))
                .on_hover_text(format!("{}\n{}", tr!("ism-ledger-flex-hover"), s.flex))
                .clicked()
            {
                *act = Some(Act::AddFlex(s.flex.clone()));
            }
            if ui.small_button(tr!("ism-ledger-copy-flex")).clicked() {
                ui.ctx().copy_text(format!("decoder {}", s.flex));
            }
        }
    });
    if let Some(msgs) = msgs.filter(|m| !m.is_empty()) {
        ui.add_space(3.0);
        ui.label(small(tr!("ism-src-messages", n = msgs.len())));
        for b in msgs {
            msg_row(ui, b, now);
        }
    }
}

/// One burst under its source: when, where, how strong and long, and what it
/// said — the decode, or its first bit row.
fn msg_row(ui: &mut egui::Ui, b: &IsmBurst, now: i64) {
    let dim = crate::theme::CYAN_DIM();
    let cell = |text: String, colour: egui::Color32| {
        egui::Label::new(RichText::new(text).size(10.5).monospace().color(colour)).truncate()
    };
    let h = ROW_H - 4.0;
    let resp = ui
        .horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = COL_GAP;
            row_cell(ui, W_AGE, h, true, cell(fmt_age((now - b.at_ms / 1000).max(0)), dim));
            row_cell(
                ui,
                W_FREQ,
                h,
                true,
                cell(format!("{:.4}", b.freq_hz / 1e6), crate::theme::TEXT()),
            );
            row_cell(ui, W_SNR, h, true, cell(format!("{:.0} dB", b.snr_db), dim));
            row_cell(ui, W_MS, h, true, cell(format!("{:.0} ms", b.len_ms), dim));
            let (text, colour) = if !b.decoded.is_empty() {
                let mut t = b.decoded.clone();
                if !b.also_read_as.is_empty() {
                    t.push_str(&format!(
                        " {}",
                        tr!("ism-msg-also", models = b.also_read_as.clone())
                    ));
                }
                (t, crate::theme::GREEN())
            } else {
                let first = b.bits.first().cloned().unwrap_or_default();
                (format!("{} {first}", tr!("ism-msg-not-decoded")), dim)
            };
            let text = if b.truncated {
                format!("{text} {}", tr!("ism-ledger-truncated"))
            } else if b.weak {
                format!("{text} {}", tr!("ism-msg-weak"))
            } else {
                text
            };
            ui.add(
                egui::Label::new(RichText::new(text).size(10.5).monospace().color(colour))
                    .truncate(),
            );
        })
        .response;
    let mut hover = tr!(
        "ism-ledger-row-hover",
        id = format!("B{:04}", b.id),
        mhz = format!("{:.4}", b.freq_hz / 1e6),
        khz = format!("{:.1}", b.width_hz / 1e3),
        ms = format!("{:.0}", b.len_ms),
        snr = format!("{:.1}", b.snr_db),
        rise = format!("{:.1}", b.rise_db)
    );
    if !b.analysis.is_empty() {
        hover.push_str(&format!("\n{}", b.analysis));
    }
    for row in b.bits.iter().take(BIT_ROWS_SHOWN) {
        hover.push_str(&format!("\n{row}"));
    }
    resp.on_hover_text(hover);
}

/// The column headings, so the numbers in a row say what they are — and what
/// re-orders the list.
fn ism_header(ui: &mut egui::Ui, narrow: bool, sort: &mut IsmSort, desc: &mut bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        // The frame's left margin, so the headings sit over their columns.
        ui.add_space(6.0);
        let mut head = |ui: &mut egui::Ui, w: f32, right: bool, text: &str, key| {
            sort_head_cell(ui, w, right, text, key, sort, desc);
        };
        head(ui, W_AGE, true, "age", Some(IsmSort::Heard));
        head(ui, W_FREQ, true, "MHz", Some(IsmSort::Frequency));
        // The model name and the device id are labels, not measurements: an
        // alphabetical sky of thermometers answers no question this window is
        // for.
        head(ui, W_KIND, false, "device", None);
        head(ui, W_DEVICE, false, "id", None);
        if !narrow {
            head(ui, W_SNR, true, "sig", Some(IsmSort::Signal));
            head(ui, W_COUNT, true, "n", Some(IsmSort::Count));
        }
        head(ui, ui.available_width().max(40.0), false, "readings · fit", Some(IsmSort::Fit));
    });
}

/// One device. Reads the way the question is asked: when, what, which one, and
/// what it said.
///
/// The fixed columns truncate and the readings column wraps, which between them
/// are what keep a row inside the window: a long model name used to be painted
/// straight over the device id beside it, and a weather station's eight readings
/// used to force the whole window wider than the screen.
fn ism_row(ui: &mut egui::Ui, r: &IsmReport, now: i64, narrow: bool, open: bool) -> egui::Response {
    let inner = egui::Frame::new()
        .fill(crate::theme::ROW_BG())
        .inner_margin(egui::Margin { left: 6, right: 6, top: 3, bottom: 3 })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            // Top-aligned, not centred: the readings wrap to two or three lines
            // and the columns beside them should stay level with the first.
            ui.horizontal_top(|ui| {
                ui.set_min_height(ROW_H);
                ui.spacing_mut().item_spacing.x = COL_GAP;

                // Age, not a clock: "how long since this spoke" is the question,
                // and a device that has gone quiet is the thing worth noticing.
                row_cell(
                    ui,
                    W_AGE,
                    ROW_H,
                    true,
                    egui::Label::new(
                        RichText::new(fmt_age(now - r.last_at))
                            .size(10.5)
                            .color(crate::theme::CYAN_DIM()),
                    )
                    .truncate(),
                );
                row_cell(
                    ui,
                    W_FREQ,
                    ROW_H,
                    true,
                    egui::Label::new(
                        RichText::new(format!("{:.4}", r.freq_hz / 1e6))
                            .size(11.0)
                            .monospace()
                            .color(crate::theme::TEXT()),
                    )
                    .truncate(),
                );
                row_cell(
                    ui,
                    W_KIND,
                    ROW_H,
                    false,
                    egui::Label::new(
                        RichText::new(format!("{} {}", fold(open), r.fmt_kind()))
                            .size(11.0)
                            .color(crate::theme::CYAN()),
                    )
                    .truncate(),
                );
                row_cell(
                    ui,
                    W_DEVICE,
                    ROW_H,
                    false,
                    egui::Label::new(RichText::new(&r.device).size(11.0).monospace().strong())
                        .truncate(),
                );
                if !narrow {
                    row_cell(
                        ui,
                        W_SNR,
                        ROW_H,
                        true,
                        egui::Label::new(
                            RichText::new(format!("{} dB", r.snr_db))
                                .size(10.5)
                                .color(crate::theme::CYAN_DIM()),
                        )
                        .truncate(),
                    );
                    // How many times it has been heard: one frame is a CRC that
                    // happened to pass, fifty is a device that is really there.
                    row_cell(
                        ui,
                        W_COUNT,
                        ROW_H,
                        true,
                        egui::Label::new(
                            RichText::new(format!("×{}", r.count))
                                .size(10.5)
                                .color(crate::theme::CYAN_DIM()),
                        )
                        .truncate(),
                    );
                }
                // The readings take whatever is left and wrap inside it, so a
                // narrow pane drops the signal columns and then folds the values
                // rather than pushing the window wider than the screen.
                let colour =
                    if r.encrypted { crate::theme::YELLOW() } else { crate::theme::GREEN() };
                ui.add(
                    egui::Label::new(RichText::new(r.fmt_readings()).size(11.0).color(colour))
                        .wrap(),
                );
            });
        });

    let resp = inner.response.interact(egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let mut hover = tr!(
        "ism-id-mhz-db-heard-first",
        protocol = r.protocol.tr(),
        device = r.device,
        e6 = format!("{:.4}", r.freq_hz / 1e6),
        snr_db = r.snr_db,
        value = r.count,
        first_at = fmt_age(now - r.first_at)
    );
    if !r.raw_hex.is_empty() {
        hover.push_str(&format!("\n\n{}", r.raw_hex));
    }
    hover.push_str(&tr!("ism-click-unfold"));
    resp.on_hover_text(hover)
}

fn fold(open: bool) -> &'static str {
    // The glyphs the recorder and ADS-B tabs fold with: ▸ and ▾ are not in
    // the bundled font and come out as empty boxes.
    if open { "▼" } else { "▶" }
}

/// A putative source, in the device list's columns: when, where, which, how
/// it keys, how strong, how often, and the best guess at what it is.
fn source_row(
    ui: &mut egui::Ui,
    s: &IsmSource,
    now: i64,
    narrow: bool,
    open: bool,
    members: usize,
) -> egui::Response {
    let dim = crate::theme::CYAN_DIM();
    let cell = |text: String, size: f32, colour: egui::Color32| {
        egui::Label::new(RichText::new(text).size(size).color(colour)).truncate()
    };
    let inner = egui::Frame::new()
        .fill(crate::theme::ROW_BG())
        .inner_margin(egui::Margin { left: 6, right: 6, top: 3, bottom: 3 })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.set_min_height(ROW_H);
                ui.spacing_mut().item_spacing.x = COL_GAP;
                row_cell(
                    ui,
                    W_AGE,
                    ROW_H,
                    true,
                    cell(fmt_age((now - s.last_ms / 1000).max(0)), 10.5, dim),
                );
                row_cell(
                    ui,
                    W_FREQ,
                    ROW_H,
                    true,
                    egui::Label::new(
                        RichText::new(format!("{:.4}", s.freq_hz / 1e6))
                            .size(11.0)
                            .monospace()
                            .color(crate::theme::TEXT()),
                    )
                    .truncate(),
                );
                let mut kind = if s.label.is_empty() {
                    tr!("ism-putative", name = s.name())
                } else {
                    s.label.clone()
                };
                if members > 0 {
                    kind.push_str(&format!(" +{members}"));
                }
                row_cell(
                    ui,
                    W_KIND,
                    ROW_H,
                    false,
                    cell(format!("{} {kind}", fold(open)), 11.0, dim),
                );
                let keying =
                    if s.modulation.is_empty() { "—".to_string() } else { s.modulation.clone() };
                row_cell(
                    ui,
                    W_DEVICE,
                    ROW_H,
                    false,
                    egui::Label::new(RichText::new(keying).size(10.5).monospace().color(dim))
                        .truncate(),
                );
                if !narrow {
                    row_cell(
                        ui,
                        W_SNR,
                        ROW_H,
                        true,
                        cell(format!("{:.0} dB", s.snr_max_db), 10.5, dim),
                    );
                    row_cell(ui, W_COUNT, ROW_H, true, cell(format!("×{}", s.count), 10.5, dim));
                }
                let guess = match s.candidates.first() {
                    Some(c) => tr!(
                        "ism-could-be-short",
                        name = c.name.clone(),
                        more = s.candidates.len() - 1
                    ),
                    None if !s.keying.is_empty() => s.keying.clone(),
                    None => tr!("ism-keying-unread"),
                };
                let guess = with_cadence(guess, s.cadence_s);
                ui.add(egui::Label::new(RichText::new(guess).size(11.0).color(dim)).truncate());
            });
        });
    let resp = inner.response.interact(egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(tr!("ism-source-row-hover"))
}
