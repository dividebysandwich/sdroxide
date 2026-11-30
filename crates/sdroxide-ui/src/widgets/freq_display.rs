//! PowerSDR-style frequency readout: each digit tunes with the scroll wheel,
//! click upper/lower half to increment/decrement, right-click to make that
//! digit the tuning step (it stays highlighted), or Shift+right-click /
//! middle-click to zero that digit and everything to its right. Compact
//! layouts use [`show_typed`]
//! instead: the same dial, but a tap on it opens a type-in field rather than
//! nudging whichever place value was under the finger.

use crate::i18n::tr;
use eframe::egui::{self, Color32, Label, RichText, Sense, Ui};
use sdroxide_types::WheelSettings;

/// The readout's design size, and the largest it is ever drawn at. Narrower
/// layouts fit smaller digits into the room they have — see `freq_module`.
pub const DIGIT_SIZE: f32 = 40.0;
/// Digit columns the readout normally carries: enough for 9.999999999 GHz,
/// which is every band this program reaches without a converter in front of
/// the radio.
pub const DIGITS: u32 = 10;
/// One more than [`DIGITS`] — for a station whose LNB/converter puts real
/// frequencies at or past 10 GHz, a QO-100 downlink chief among them. Callers
/// decide which a radio needs; see `SdroxideApp::readout_digits`. Kept
/// conditional rather than paid by every radio: the extra column costs the
/// top strip a full digit's width, and the packer already runs tight.
pub const DIGITS_EXT: u32 = 11;
/// The lit digits' amber, shared by both readouts, the type-in field and the
/// S-meter's LED face.
///
/// The readout is the one number an operator reads from across the shack, so
/// it does not get to be low-contrast: on a light theme the same amber is
/// taken down to 6.3:1 rather than glowing at 1.7:1 on a white module face.
pub(crate) fn digit_ink() -> Color32 {
    if crate::theme::is_light() {
        Color32::from_rgb(0x8f, 0x50, 0x00)
    } else {
        Color32::from_rgb(255, 209, 66)
    }
}

/// The largest place a right-click on the readout can make the tuning step:
/// 10^6, the 1 MHz that Settings → Controls stops at. A click further left
/// does nothing rather than set a step the settings field would not hold.
const MAX_STEP_PLACE: u32 = 6;

/// What one frame of [`show`] asks for: a new frequency, a new tuning step,
/// both `None` when the operator touched nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Edit {
    /// The dial was moved: tune here.
    pub hz: Option<f64>,
    /// A digit was right-clicked: make this [`WheelSettings::tune_step_hz`].
    pub step_hz: Option<f64>,
}

/// The digit column a tuning step lights: the place of its leading digit, so
/// 100 Hz lights the hundreds and 2.5 kHz or 9 kHz the kilohertz — the lowest
/// digit a step of that size can change on its own grid. `None` for a step
/// under 1 Hz or past the readout's `digits` columns.
fn step_place(step_hz: f64, digits: u32) -> Option<u32> {
    if !step_hz.is_finite() || step_hz < 1.0 {
        return None;
    }
    let step = step_hz.round() as i64;
    (0..digits).rev().find(|&p| 10i64.pow(p) <= step)
}

/// Shows `hz` as a `digits`-column tunable readout — [`DIGITS`] on every radio
/// this program reaches without a converter, [`DIGITS_EXT`] on one whose
/// LNB/converter offset puts it past 10 GHz. Returns `Some(new_hz)` on change, in
/// [`Edit::hz`].
///
/// `wheel` supplies the operator's pointer preferences: `digit_wheel` turns the
/// per-digit scroll stepping off for anyone who would rather scroll the page,
/// and `invert` flips the wheel direction to match the panadapter. Its
/// `tune_step_hz` is the digit drawn highlighted, and a right-click on a digit
/// asks for that digit's place as the new step in [`Edit::step_hz`] — the
/// caller owns the setting and saves it.
///
/// `size` is the digit height; the caller fits it to the room it actually has
/// (see `freq_module`). [`DIGIT_SIZE`] is the design size a desktop uses.
///
/// `ink` overrides the lit digits' amber. `None` is the resting dial; the one
/// caller that passes a colour is the readout following the transmitter onto a
/// repeater's input, where the number on the front of the radio is no longer
/// the frequency it is listening on and has to say so.
pub fn show(
    ui: &mut Ui,
    id: egui::Id,
    hz: f64,
    wheel: WheelSettings,
    size: f32,
    ink: Option<Color32>,
    digits: u32,
) -> Edit {
    // Double-click turns the readout into the same type-in field the compact
    // layout opens with a tap (`show_typed`): the two share the editor, its
    // MHz prefill and its parser.
    let edit_id = id.with("edit");
    if let Some(text) = ui.data(|d| d.get_temp::<String>(edit_id)) {
        return Edit { hz: edit_field(ui, id, edit_id, text, size, digits), step_hz: None };
    }
    let lit = ink.unwrap_or_else(digit_ink);
    let mut freq = hz.round().max(0.0) as i64;
    let orig = freq;
    let mut open_edit = false;
    let step_at = step_place(wheel.tune_step_hz, digits);
    let mut new_step = None;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        for p in (0..digits).rev() {
            if p < digits - 1 && (p + 1) % 3 == 0 {
                ui.add(Label::new(
                    RichText::new(".").monospace().size(size).color(crate::theme::gray(110)),
                ));
            }

            let step = 10i64.pow(p);
            let digit = (freq / step) % 10;
            let leading_zero = p > 0 && freq < step;
            let color = if leading_zero { crate::theme::gray(70) } else { lit };

            // Reserved before the digit so the step highlight lands behind
            // its ink, not over it.
            let backing = ui.painter().add(egui::Shape::Noop);
            let resp = ui
                .add(
                    Label::new(
                        RichText::new(format!("{digit}")).monospace().size(size).color(color),
                    )
                    .sense(Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::ResizeVertical)
                .on_hover_text(format!(
                    "{}\n{}\n{}",
                    tr!("freqdisplay-double-click-type-frequency"),
                    tr!("freqdisplay-right-click-sets-step"),
                    tr!("freqdisplay-shift-right-click-zeros"),
                ));

            // The digit the wheel tunes by sits on a tinted block of its own
            // ink: readable at a glance, and distinct from the hover underline.
            if step_at == Some(p) {
                ui.painter().set(
                    backing,
                    egui::Shape::rect_filled(resp.rect, 3.0, lit.gamma_multiply(0.25)),
                );
            }

            if resp.hovered() {
                ui.painter().hline(resp.rect.x_range(), resp.rect.bottom() - 1.0, (2.0, lit));
                let acc_id = id.with("acc").with(p);
                let mut acc = ui.data(|d| d.get_temp::<f32>(acc_id)).unwrap_or(0.0);
                let detents = if wheel.digit_wheel {
                    let n = crate::widgets::wheel_detents(ui, false, &mut acc);
                    if wheel.invert { -n } else { n }
                } else {
                    0.0
                };
                ui.data_mut(|d| d.insert_temp(acc_id, acc));
                freq = (freq + step * detents as i64).max(0);
            }

            if resp.double_clicked() {
                // Handled by the editor below; do not also step the digit.
                open_edit = true;
            } else if resp.clicked() {
                // Remember the frequency as it was *before* this step, so a
                // double-click can put it back when it opens the editor — the
                // first click of the pair has already stepped a digit.
                ui.data_mut(|d| d.insert_temp(id.with("preclick"), orig));
                if let Some(pos) = resp.interact_pointer_pos() {
                    if pos.y < resp.rect.center().y {
                        freq += step;
                    } else {
                        freq = (freq - step).max(0);
                    }
                }
            }

            // Shift+right-click or middle-click: a quick way to reset the
            // dial without walking every digit down by hand. Zeros this digit
            // and everything to its right, so clicking the 5 in 7.090.054
            // gives 7.090.000 and clicking the 4 gives 7.090.050.
            //
            // A plain right-click makes this digit's place the tuning step
            // instead; the frequency is left alone.
            // Why: KC2RGW 2026-11-23: "a right click on the VFO sets the step
            //      for tuning".
            let shift = ui.input(|i| i.modifiers.shift);
            if resp.middle_clicked() || (shift && resp.secondary_clicked()) {
                freq = zero_from_digit(freq, step);
            } else if resp.secondary_clicked() && p <= MAX_STEP_PLACE {
                new_step = Some(step as f64);
            }
        }
        ui.add(Label::new(RichText::new(" Hz").size(size * 0.3).color(crate::theme::gray(140))));
    });

    if open_edit {
        // Open on the frequency the operator double-clicked, not one digit
        // away from it: the first click of the double has stepped a digit, and
        // that step is undone here.
        let back = ui.data(|d| d.get_temp::<i64>(id.with("preclick"))).unwrap_or(orig);
        ui.data_mut(|d| {
            d.insert_temp(edit_id, format_mhz(back as f64));
            d.insert_temp(id.with("fresh"), true);
        });
        return Edit { hz: (back != orig).then_some(back as f64), step_hz: None };
    }
    Edit { hz: (freq != orig).then_some(freq as f64), step_hz: new_step }
}

/// Floor `freq` to a multiple of `step * 10`: zeros the digit at `step`'s
/// place and every digit to its right, leaving everything above it alone.
fn zero_from_digit(freq: i64, step: i64) -> i64 {
    let modulus = step * 10;
    freq - freq % modulus
}

/// The readout for a compact layout: the same lit dial, but one click target.
///
/// Per-digit halves are mouse furniture. On the small screens the compact
/// tiers dress, a fingertip covers two or three digits, and a mis-tap tunes
/// the rig by whichever place value happened to be underneath — so here a tap
/// anywhere on the number opens a type-in field prefilled with the frequency
/// in MHz. Enter tunes, Escape or a tap elsewhere leaves the VFO alone.
/// Losing the per-digit targets is also what lets the compact boxes shrink
/// the digits below comfortable clicking size.
///
/// Returns `Some(new_hz)` when a typed frequency is committed. `ink` and
/// `digits` are [`show`]'s.
pub fn show_typed(
    ui: &mut Ui,
    id: egui::Id,
    hz: f64,
    size: f32,
    ink: Option<Color32>,
    digits: u32,
) -> Option<f64> {
    let edit_id = id.with("edit");
    match ui.data(|d| d.get_temp::<String>(edit_id)) {
        Some(text) => edit_field(ui, id, edit_id, text, size, digits),
        None => {
            show_dial(ui, id, edit_id, hz, size, ink, digits);
            None
        }
    }
}

/// The dial in its resting state: the digits of [`show`], drawn without their
/// per-digit senses, behind one whole-row click target that opens the editor.
fn show_dial(
    ui: &mut Ui,
    id: egui::Id,
    edit_id: egui::Id,
    hz: f64,
    size: f32,
    ink: Option<Color32>,
    digits: u32,
) {
    let lit = ink.unwrap_or_else(digit_ink);
    let freq = hz.round().max(0.0) as i64;
    let row = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            for p in (0..digits).rev() {
                if p < digits - 1 && (p + 1) % 3 == 0 {
                    ui.add(Label::new(
                        RichText::new(".").monospace().size(size).color(crate::theme::gray(110)),
                    ));
                }
                let step = 10i64.pow(p);
                let digit = (freq / step) % 10;
                let leading_zero = p > 0 && freq < step;
                let color = if leading_zero { crate::theme::gray(70) } else { lit };
                ui.add(Label::new(
                    RichText::new(format!("{digit}")).monospace().size(size).color(color),
                ));
            }
            ui.add(Label::new(
                RichText::new(" Hz").size(size * 0.3).color(crate::theme::gray(140)),
            ));
        })
        .response;

    let resp = ui
        .interact(row.rect, id.with("dial"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::Text)
        .on_hover_text(tr!("freqdisplay-tap-type-frequency"));
    if resp.hovered() {
        ui.painter().hline(row.rect.x_range(), row.rect.bottom() - 1.0, (2.0, lit));
    }
    if resp.clicked() {
        ui.data_mut(|d| {
            d.insert_temp(edit_id, format_mhz(hz));
            // Marks the editor's first frame, when it takes focus and selects
            // the prefill so typing replaces it.
            d.insert_temp(id.with("fresh"), true);
        });
    }
}

/// The digit-and-dot template a `digits`-column readout spans — "0.000.000.000"
/// at [`DIGITS`], one more leading zero at [`DIGITS_EXT`]. Grouped the same way
/// [`show`] draws it, so the template is always as wide as the dial it stands
/// in for.
fn digit_template(digits: u32) -> String {
    let mut s = String::with_capacity(digits as usize + 3);
    for p in (0..digits).rev() {
        if p < digits - 1 && (p + 1) % 3 == 0 {
            s.push('.');
        }
        s.push('0');
    }
    s
}

/// The type-in field the dial turns into, in the dial's own font and ink.
fn edit_field(
    ui: &mut Ui,
    id: egui::Id,
    edit_id: egui::Id,
    mut text: String,
    size: f32,
    digits: u32,
) -> Option<f64> {
    let field_id = id.with("field");
    let mut out = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        // Sized so the box the dial sits in does not move when it turns into
        // the editor: the field spans what the digits spanned.
        let digits_w = ui
            .painter()
            .layout_no_wrap(digit_template(digits), egui::FontId::monospace(size), Color32::WHITE)
            .size()
            .x;
        let resp = crate::chrome::field(
            ui,
            egui::TextEdit::singleline(&mut text)
                .id(field_id)
                .font(egui::FontId::monospace(size))
                .text_color(digit_ink())
                .margin(egui::Margin::ZERO)
                .desired_width(digits_w),
        );
        ui.add(Label::new(RichText::new(" MHz").size(size * 0.3).color(crate::theme::gray(140))));

        if ui.data_mut(|d| d.remove_temp::<bool>(id.with("fresh"))).is_some() {
            resp.request_focus();
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), field_id) {
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(text.chars().count()),
                )));
                state.store(ui.ctx(), field_id);
            }
        }

        // Enter, Escape and a tap elsewhere all drop focus and close the
        // editor; only Enter carrying a parsable number tunes anything.
        let done = resp.lost_focus();
        if done && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            out = parse_mhz(&text, digits);
        }
        if done {
            ui.data_mut(|d| d.remove_temp::<String>(edit_id));
        } else {
            ui.data_mut(|d| d.insert_temp(edit_id, text));
        }
    });
    out
}

/// `hz` as the MHz string the editor is prefilled with — "14.074", not
/// "14.074000", so the digits the operator is about to replace are the ones
/// that carry information.
fn format_mhz(hz: f64) -> String {
    let s = format!("{:.6}", hz.max(0.0) / 1e6);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A typed MHz value as Hz. Accepts the decimal comma half the world types.
/// `None` — nothing to tune to — for anything unparsable or out of range for
/// `digits` columns (`1e`*`digits`* Hz and up — [`DIGITS`] refuses 10 GHz and
/// past it, [`DIGITS_EXT`] refuses 100 GHz and past it).
///
/// Gated by `digits` rather than a single generous ceiling: accepting a
/// number the *resting* dial cannot hold would just have `show_dial` truncate
/// it silently right back to a wrong-looking readout the moment focus left
/// the field — the same corruption naming `digits` here exists to prevent.
fn parse_mhz(s: &str, digits: u32) -> Option<f64> {
    let mhz: f64 = s.trim().replace(',', ".").parse().ok()?;
    let hz = (mhz * 1e6).round();
    let max = 10f64.powi(digits as i32);
    (hz.is_finite() && (0.0..max).contains(&hz)).then_some(hz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_frequencies_parse_as_mhz() {
        assert_eq!(parse_mhz("14.074", DIGITS), Some(14_074_000.0));
        assert_eq!(parse_mhz(" 7,1 ", DIGITS), Some(7_100_000.0), "decimal comma");
        assert_eq!(parse_mhz("0.4776", DIGITS), Some(477_600.0));
        assert_eq!(parse_mhz("", DIGITS), None);
        assert_eq!(parse_mhz("ten", DIGITS), None);
        assert_eq!(parse_mhz("-7.1", DIGITS), None, "a negative frequency is a typo");
        assert_eq!(parse_mhz("1e7", DIGITS), None, "10 THz is out of every range");
    }

    /// The QO-100 beacon (10489.75 MHz) is exactly the case [`DIGITS_EXT`]
    /// exists for: refused at the normal digit count, where the resting dial
    /// could not show it without silently dropping its leading digit, and
    /// accepted once the radio's own converter has earned it the extra column.
    #[test]
    fn a_ten_gigahertz_frequency_needs_the_extended_digit_count() {
        assert_eq!(parse_mhz("10489.75", DIGITS), None, "10 GHz+ needs DIGITS_EXT");
        assert_eq!(parse_mhz("10489.75", DIGITS_EXT), Some(10_489_750_000.0));
    }

    #[test]
    fn the_prefill_round_trips_and_sheds_trailing_zeros() {
        assert_eq!(format_mhz(14_074_000.0), "14.074");
        assert_eq!(format_mhz(7_000_000.0), "7");
        assert_eq!(format_mhz(477_612.0), "0.477612");
        assert_eq!(format_mhz(0.0), "0");
        for hz in [14_074_000.0, 7_000_000.0, 477_612.0] {
            assert_eq!(
                parse_mhz(&format_mhz(hz), DIGITS),
                Some(hz),
                "prefill for {hz} did not round-trip"
            );
        }
    }

    /// [`digit_template`] has to measure exactly as wide as what [`show`]
    /// draws for the same `digits`, or the type-in field jumps sideways when
    /// the dial turns into it — the whole reason it exists rather than a
    /// literal.
    #[test]
    fn the_digit_template_groups_the_same_way_the_dial_does() {
        assert_eq!(digit_template(DIGITS), "0.000.000.000");
        assert_eq!(digit_template(DIGITS_EXT), "00.000.000.000");
    }

    #[test]
    fn the_step_lights_the_place_of_its_leading_digit() {
        assert_eq!(step_place(1.0, DIGITS), Some(0));
        assert_eq!(step_place(10.0, DIGITS), Some(1));
        assert_eq!(step_place(100.0, DIGITS), Some(2));
        assert_eq!(step_place(1_000.0, DIGITS), Some(3));
        assert_eq!(step_place(1_000_000.0, DIGITS), Some(6));
        // Off-decade steps light the lowest digit they can change.
        assert_eq!(step_place(500.0, DIGITS), Some(2));
        assert_eq!(step_place(2_500.0, DIGITS), Some(3));
        assert_eq!(step_place(9_000.0, DIGITS), Some(3));
        assert_eq!(step_place(12_500.0, DIGITS), Some(4));
        // A step typed a hair off a decade is still that decade.
        assert_eq!(step_place(999.6, DIGITS), Some(3));
        // Nothing to light for no step, or a nonsense one.
        assert_eq!(step_place(0.0, DIGITS), None);
        assert_eq!(step_place(0.4, DIGITS), None);
        assert_eq!(step_place(f64::NAN, DIGITS), None);
        // A step wider than the readout lights its leftmost digit.
        assert_eq!(step_place(1e12, DIGITS), Some(DIGITS - 1));
    }

    #[test]
    fn shift_right_click_zeros_the_digit_and_everything_right_of_it() {
        // 7,090,054 Hz: right-clicking the tens digit ("5", step 10) clears
        // the tens and units, right-clicking the units digit ("4", step 1)
        // clears only itself.
        assert_eq!(zero_from_digit(7_090_054, 10), 7_090_000);
        assert_eq!(zero_from_digit(7_090_054, 1), 7_090_050);
        // A higher digit works the same way: zeroing the ten-thousands digit
        // ("9") clears everything below it too.
        assert_eq!(zero_from_digit(7_090_054, 10_000), 7_000_000);
        // Zeroing a digit that is already zero still clears what's to its
        // right.
        assert_eq!(zero_from_digit(7_090_054, 100), 7_090_000);
        // Zeroing a digit above the whole frequency just gives zero.
        assert_eq!(zero_from_digit(7_090_054, 10_000_000_000), 0);
    }
}
