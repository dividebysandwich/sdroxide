//! The control strip along the top of the window.
//!
//! One method per module in the strip, all called from [`SdroxideApp::top_bar`]
//! in the order they appear: frequency, S-meter, VFO/RIT, band and mode,
//! RX filter, sub-RX, TX, the skimmer and display popups, and the window
//! buttons. Each pushes [`Command`]s rather than touching the controller, so
//! the whole strip is a pure function of the state it draws from.
//!
//! Only the desktop draws that full strip, and it lays it out itself rather
//! than letting a wrapping row break wherever a box happens not to fit: every
//! box is one uniform height with its controls in up to two rows, every width
//! is measured before anything is drawn, [`plan_top_strip`] picks the row
//! breaks that come out balanced, and each row's leftover goes to the boxes
//! that can use it — the S-meter widens, sliders lengthen, chips spread — so
//! the strip meets the right edge instead of leaving a ragged gap there.
//!
//! A tablet keeps the readout and the S-meter at full size and folds
//! everything else into menus; a phone stacks a compact readout, the meter and
//! one row of menu chips. And a tablet-tier window too *short* for even two
//! stacked rows — a 1280x720 panel — gets the single-row strip: the VFO box
//! (a type-in readout over an S-meter bar) beside a thumb-sized PTT and two
//! rows of menu buttons stretched to the edge of the screen.

use crate::i18n::{Tr, tr};
use eframe::egui::{self, Color32, ComboBox, DragValue, RichText, Slider};
use sdroxide_types::{
    AgcMode, AmpLevel, BURST_MS_RANGE, Band, Command, CwEngine, DCS_CODES, DIV_FREEZE_ELEMENT,
    DIV_MODE_ELEMENT, DIV_RATE_ELEMENT, DIV_RESET_ELEMENT, DeviceCaps, Direction, DiversityMode,
    GainElement, GainUnit, MAX_OFFSET_HZ, Mode, NrEngine, NrLevel, NrStrength, RadioState, RxId,
    Shift, SkimmerKind, SpectrumDetail, Speed, SubTone, ToneMode, Vfo,
};

use crate::widgets::{freq_display, smeter};

use crate::app::SdroxideApp;
use crate::app::panels::digi_freq_for_band;
use crate::chrome::StyledCombo;

/// Width of the VFO A/B column in the frequency box.
const AB_W: f32 = 68.0;
/// Text size whose chip height the link chip above the A/B selector takes —
/// the size the radio strip's LINK switch uses, because it is the same
/// switch. (The chip itself carries a painted symbol, not text: see
/// [`crate::chrome::chip_link`].)
const LINK_TEXT: f32 = 11.0;
/// Vertical gap between the link chip and the A/B selector under it.
const LINK_GAP: f32 = 4.0;
/// What the RIG box's receiving-antenna chip says, in the one place the width
/// measurement and the chip itself both read it from.
const RX_ANT_LABEL: &str = "RX ANT";
const PA_LABEL: &str = "PA";
/// What the same chip says on an ELAD FDM-DUO, where the extra port is the
/// 0 dBm RF OUT for a transverter rather than a receiving antenna.
const XVTR_LABEL: &str = "XVTR";
/// The ELAD receive socket a transverter's IF comes back on.
const XVTR_RX_SOCKET: &str = "RX only";
/// What the RIG box's antenna-tuner chips say, read by the width measurement
/// and the chips alike. The tune chip wears the second while a tune runs, so
/// the box is measured against the wider of the two.
const ATU_TUNE_LABEL: &str = "TUNE";
const ATU_TUNING_LABEL: &str = "TUNING";
const ATU_BYPASS_LABEL: &str = "BYP";
/// The tune box's SWR bar: how wide it is drawn, and the reading that fills it.
/// 3:1 is where a transmitter's own protection usually starts folding back, and
/// past it the colour has already said everything the length could.
const SWR_BAR_W: f32 = 72.0;
const SWR_BAR_TOP: f32 = 3.0;
/// Below this the match is unremarkable, and the bar is green.
const SWR_GOOD: f32 = 1.5;
/// The readout beside the bar is measured against this, so the box does not
/// change width as the reading does.
const SWR_READOUT_W: &str = "99.9";
/// Width of the frequency box's right column (inactive VFO + band/mode chip).
const RIGHT_W: f32 = 96.0;
/// Width of the S-meter box at its design size. It has no ceiling: the bar and
/// trace faces scale to any width, and the needle face parks its scale at
/// [`crate::widgets::smeter::NEEDLE_FACE_MAX_W`] and centres it — so the meter
/// is the strip's bottomless width absorber, and a row that carries it always
/// reaches the right edge.
const SMETER_W: f32 = 250.0;
/// What the diversity mode chip reads, by whether it is combining. Measured
/// and drawn from the same pair, so the box cannot be planned around a label
/// it does not carry.
const DIV_MODE_LABELS: [&str; 2] = ["CANCEL", "COMBINE"];
/// What the SDRplay IF chip reads: the intermediate frequency itself, the
/// axis the API names it on (`IF_ZERO`, `IF_1_620`). Measured and drawn from
/// the same pair.
const SDRPLAY_IF_ZERO_LABEL: &str = "IF 0";
const SDRPLAY_IF_LOW_LABEL: &str = "IF 1.62M";

/// The SDRplay SR chip's label: the rate in the fewest characters that name it
/// exactly — `SR 2M`, `SR 62.5k`.
fn sdrplay_rate_label(hz: f64) -> String {
    let (v, unit) = if hz >= 1e6 { (hz / 1e6, "M") } else { (hz / 1e3, "k") };
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("SR {s}{unit}")
}

/// Whether anything in the NR picker works on this receiver's audio: an
/// engine, HUM or SK, DECRACKLE in NFM — each only where it acts. SAM-MRC is
/// a mode now, read off the band/mode chip.
/// DE-EMPH is not counted: it is the receiver's match to the transmitter's
/// pre-emphasis, on by default, not noise reduction.
// Why: HDZ 2026-11-29: "der NR chip muss hell werden, wenn irgendwas in ihm an
//      ist, auch ein Filter".
fn nr_menu_works(rx: &sdroxide_types::RxState) -> bool {
    rx.noise_reduction.is_on()
        || rx.hum_filter
        || rx.sk_filter
        || (rx.mode == Mode::Nfm && rx.fm_decrackle)
}

/// Whether the receiver runs SAM-MRC: SAM with its sidebands combined by MRC.
/// The engine knows it as SAM with a sideband mode; the operator sees a mode
/// of its own (see [`sam_mrc_chip`]).
fn sam_mrc_on(rx: &sdroxide_types::RxState) -> bool {
    use sdroxide_types::SamSideband as S;
    rx.mode == Mode::Sam && matches!(rx.sam_sideband, S::Mrc | S::MrcNr)
}

/// Width of the sub-receiver box at its design size.
const SUB_W: f32 = 404.0;
/// How much a box that grows by lengthening its slider rails or widening its
/// offset fields (RX, TX, SUB) may add to them.
const RAIL_STRETCH_MAX: f32 = 240.0;
/// The NR picker's least width: the SK row on one line.
const NR_POPUP_MIN_W: f32 = 720.0;
/// How much the VFO/RIT box may add to its controls. Far short of
/// [`RAIL_STRETCH_MAX`], because unlike a rail neither of its rows has
/// anything to *do* with the width: past its label a chip is padding, and past
/// a signed 4-digit offset an Hz field is empty. Left uncapped it took the
/// whole of a row's slack — a 500 pt box of four huge chips over two 230 pt
/// fields reading "0 Hz", with the leftover it still couldn't absorb justified
/// into a gap beside it — while the row below overflowed onto a third.
const VFO_STRETCH_MAX: f32 = 72.0;
/// Length the strip's stretchable rails — the RX box's Vol and SQL, the TX
/// box's Drive and Tune — are *priced* at when a box is measured, and drawn at
/// when its row has nothing to spare.
///
/// Deliberately shorter than the style's `slider_width`: a box reserves its
/// widest row, and every point of that reservation is a point the packer has
/// to find before it can keep two boxes on one row. The rails are the one
/// thing on those rows that reads the same at any length, so they are what
/// gives — and they get it all straight back as the box's stretch, so nothing
/// changes on a row with room to spare. Reserving the full 84 pt each cost the
/// strip a whole row on the narrowest desktop window: RX, TX, Display and
/// System together came to 1425 pt of a 1377 pt pane and Display and System
/// spilled onto a third row, which costs the waterfall far more height than
/// two short rails cost the eye. See `the_desktop_strip_packs_a_cat_rig_into_two_rows`.
const STRIP_RAIL_W: f32 = 48.0;
/// How much a box that grows by widening its chips (Display, System) may be
/// stretched to, as a factor of its natural width.
const CHIP_STRETCH_FACTOR: f32 = 2.0;
/// The VFO/RIT box's utility chips — the labels its top row is measured and
/// drawn from.
const VFO_CHIPS: [&str; 4] = ["A↔B", "A→B", "SPLIT", "SUB"];

/// The clipboard chip, after A→B: A→B copies within this radio, the
/// clipboard to another. Only drawn while another radio is open.
const CLIP_CHIP: &str = "📋";
/// The repeater chips that follow them on the same row: the transmit shift and
/// the tone that goes out under it.
///
/// In this box rather than one of their own because they belong with the other
/// three things that decide where and how this radio transmits relative to
/// where it listens — split, RIT and XIT — and because the strip has no room
/// for another box. Both labels are fixed rather than showing the setting: a
/// chip whose label grew from "TONE" to "88.5" would change width and move
/// every chip beside it each time the operator picked a tone. What is set is in
/// the hover text and, at a glance, in whether the chip is lit.
const DUPLEX_CHIP: &str = "DUPLEX";
const TONE_CHIP: &str = "TONE";
/// Width of a RIT/XIT offset field on the desktop: a signed 4-digit offset
/// plus " Hz".
const HZ_FIELD_W: f32 = 74.0;
/// Horizontal gap between the controls inside a two-row box — the
/// `item_spacing` every condensed box sets, and therefore the gap its
/// measurement has to count.
const MODULE_ROW_SPACING: f32 = 5.0;
/// Width of the value readout riding beside the TX Drive and Tune sliders
/// ("100%" in a drag-value frame). Calibrated at the desktop tier, like the
/// RX box's row figures; `the_condensed_tx_box_fits_its_rows` keeps it honest.
const TX_SLIDER_VALUE_W: f32 = 48.0;
/// Width of the condensed TX box's mic column: the "Mic" label over a vertical
/// rail. Calibrated the same way, guarded by the same test.
const TX_MIC_COL_W: f32 = 30.0;
/// Width of the condensed TX box's transmit-audio column, which stands in the
/// mic column's place in the modes where the microphone is not the payload
/// (issue #186). Wider than [`TX_MIC_COL_W`] because its caption is its
/// readout — the level in dB, permanently on screen rather than behind a hover
/// — and "-40 dB" is what it has to fit: 30 pt of it at the desktop tier,
/// against the 18 the word "Mic" takes. Same calibration, same test.
const TX_LEVEL_COL_W: f32 = 36.0;
/// Width of the condensed TX box's envelope-processor column, which stands
/// beside the mic column in voice single sideband (issue #294). Wide enough
/// for the word "CESSB" over its rail — 30 pt of it at the desktop tier, the
/// caption being the name here rather than a readout — and calibrated the same
/// way as the two columns above, guarded by the same test.
const TX_CESSB_COL_W: f32 = 36.0;
/// Padding between the TX rows' readouts and the mic column, so the vertical
/// rail stands apart from the sliders beside it.
const TX_MIC_GAP: f32 = 16.0;
/// Text size of the band/mode chip's label.
const BAND_MODE_TEXT: f32 = 14.0;
/// How much taller the band/mode chip stands than a plain one. Band and mode
/// are what an operator changes most, and the chip opens the longest menu in
/// the program; standing taller — and lit in the palette's green rather than
/// the fill every other chip wears — is what makes it findable at a glance
/// among a strip of chips instead of one more of them. Green and not the
/// palette's pink: pink doubles as the error colour in most of the themes, and
/// a permanently red button on the bar reads as something being wrong.
const BAND_MODE_EXTRA_H: f32 = 10.0;
/// Below this the frequency digits stop reading as a dial, so the box sheds
/// something else rather than shrinking them further.
const MIN_DIGIT: f32 = 22.0;
/// Largest digit size the phone box uses, and its height. Digits big enough to
/// tune with a thumb, in a box that leaves the waterfall the screen.
const PHONE_DIGIT_MAX: f32 = 30.0;
const PHONE_FREQ_H: f32 = 42.0;
/// Height of the phone's S-meter box.
const PHONE_SMETER_H: f32 = 40.0;
/// How narrow the phone's S-meter may be squeezed to make room for the menu
/// chips beside it. Below this the scale has no room left to be read on.
const PHONE_SMETER_MIN_W: f32 = 80.0;
/// How wide it may grow. The needle's radius comes from the box width — its arc
/// is a chord across it — so a wider box means a *taller* arc, and past this it
/// would draw the ends of the scale below a 40 pt box. See
/// `the_phone_smeter_keeps_its_scale_inside_its_box`.
const PHONE_SMETER_MAX_W: f32 = 220.0;
/// Least ink-to-edge a stretched menu chip is allowed: below this the label
/// stops reading as being *in* the chip. A chip drawn to an exact size centres
/// its text and lets it hang over the edges rather than clipping it, so this is
/// what decides when the labels have to shrink instead. See [`plan_phone_tail`].
const MENU_TEXT_PAD: f32 = 5.0;
/// How small a stretched menu chip's label may be set. Four characters at this
/// size on a phone held at arm's length is the floor; a narrower screen than
/// that keeps the size and overhangs the cell, which reads better than a label
/// nobody can make out.
const MENU_TEXT_MIN: f32 = 11.0;
/// The compact strip's PTT: its label and text size. The spaces are padding —
/// it is the one chip on the row worth more of a target than its label needs.
const PTT_LABEL: &str = " PTT ";
const PTT_TEXT: f32 = 15.0;
/// What the compact PTT chip says on hover. Hover is a pointing device's
/// affordance — a finger never sees this — so it leads with the half that
/// only a mouse has. See [`SdroxideApp::held_ptt`].
const PTT_HOLD_HINT: &str = "Hold to transmit — a click latches it on, and the next press lets go";
/// Digit sizes of the single-row strip's readout. It is a type-in field — tap
/// and type, no per-digit targets — so the floor is about reading the
/// frequency, not hitting one digit of it.
const STRIP_DIGIT_MIN: f32 = 18.0;
const STRIP_DIGIT_MAX: f32 = 30.0;
/// Vertical gap between the strip's two button rows — and so, with two chip
/// heights, what sets the height of everything on the strip.
const STRIP_ROW_GAP: f32 = 6.0;
/// Text size of the strip's PTT label. The chip around it is padded wider
/// than any grid button and stands the strip's full height, because it is the
/// one control worth a whole thumb.
const STRIP_PTT_TEXT: f32 = 17.0;

/// What a digit size costs the frequency readout, and what size fits a width.
///
/// The readout is `digits` fixed-width digits ([`freq_display::DIGITS`]
/// normally, [`freq_display::DIGITS_EXT`] on a radio whose converter reaches
/// past 10 GHz — see [`SdroxideApp::readout_digits`]), three group separators
/// and a " Hz" tail, spaced 1 pt apart — so its width is linear in the digit
/// size, and one measurement of the live fonts gives the slope. Inverting
/// that is what lets one formula serve a 360 pt phone and a 2560 pt desktop.
struct ReadoutFit {
    /// Width per point of digit size.
    per_pt: f32,
    /// Height per point of digit size.
    h_per_pt: f32,
    /// The 1 pt gaps between the readout's pieces — `digits` digits, 3 dots
    /// and the " Hz" tail — added once rather than per point of size.
    gaps: f32,
}

impl ReadoutFit {
    /// Everything up to the group separators scales with the digit size, and
    /// `freq_display` draws " Hz" at 0.3x it, so one reference measurement of
    /// each glyph is enough.
    fn measure(ui: &egui::Ui, digits: u32) -> Self {
        const REF: f32 = 40.0;
        let w = |s: &str, f: egui::FontId| {
            ui.painter().layout_no_wrap(s.to_owned(), f, Color32::WHITE).size()
        };
        let digit = w("0", egui::FontId::monospace(REF));
        let dot = w(".", egui::FontId::monospace(REF)).x;
        let hz = w(" Hz", egui::FontId::proportional(REF)).x;
        Self {
            per_pt: (digits as f32 * digit.x + 3.0 * dot + 0.3 * hz) / REF,
            h_per_pt: digit.y / REF,
            gaps: (digits + 3) as f32,
        }
    }

    /// Width of the readout at `size`, including `freq_display`'s 1 pt spacing
    /// between its pieces.
    fn width(&self, size: f32) -> f32 {
        size * self.per_pt + self.gaps
    }

    fn height(&self, size: f32) -> f32 {
        size * self.h_per_pt
    }

    /// The largest digit size whose readout fits `budget`. Uncapped and
    /// unfloored — callers clamp to their own limits.
    fn fit(&self, budget: f32) -> f32 {
        (budget - self.gaps) / self.per_pt
    }
}

/// The frequency box's measured geometry — see
/// [`SdroxideApp::freq_box_plan`]: the digit size, the two side columns, the
/// readout between them, and the outer width the box reserves around it all.
struct FreqBoxPlan {
    size: f32,
    ab_w: f32,
    right_w: f32,
    readout_w: f32,
    readout_h: f32,
    box_w: f32,
}

/// The geometry of the short-screen single-row strip, planned before anything
/// is drawn.
///
/// Everything on the strip shares one height — two grid rows of chips — and
/// the width splits three ways: the VFO box hugs its readout, the PTT hugs its
/// label, and the button grid stretches over whatever is left, which is what
/// makes the buttons scale with the screen.
struct ShortStrip {
    /// Digit size the readout gets.
    digit: f32,
    /// The VFO box, outer width.
    box_w: f32,
    /// The one shared height: two chip rows and the gap between them.
    box_h: f32,
    /// The button grid's width, and the uniform cell width of each of its rows.
    grid_w: f32,
    cell1_w: f32,
    cell2_w: f32,
}

/// The measured widths and heights [`plan_short_strip`] works from — taken
/// off the live style when the strip is drawn, and given as plain numbers by
/// the layout tests.
struct StripChips {
    /// A grid chip's height.
    chip_h: f32,
    /// The active-VFO tag's width.
    tag_w: f32,
    /// The band/mode chip's width at its current label.
    bm_w: f32,
    /// The PTT's width; 0 for a rig that cannot transmit.
    ptt_w: f32,
    /// Each grid row: its cell count, and the width its widest label's chip
    /// measures on its own.
    row1: (usize, f32),
    row2: (usize, f32),
}

/// Plan the strip for `avail` points of row. A free function of measured
/// numbers so the arithmetic can be tested without an app around it. `gap`
/// separates the strip's three blocks, `cell_gap` the grid's cells.
fn plan_short_strip(
    avail: f32,
    fit: &ReadoutFit,
    c: &StripChips,
    gap: f32,
    cell_gap: f32,
) -> ShortStrip {
    let box_h = 2.0 * c.chip_h + STRIP_ROW_GAP;
    // Equal cells sized by the row's widest label, so stretching the rows to
    // the same width never squeezes one chip below its own text.
    let row_min = |(n, w): (usize, f32)| n as f32 * w + (n - 1) as f32 * cell_gap;
    let grid_min = row_min(c.row1).max(row_min(c.row2));
    let gaps = if c.ptt_w > 0.0 { 2.0 } else { 1.0 } * gap;
    // The digits get whatever the PTT and the grid at its minimum leave over —
    // box margins, the VFO tag and its gap already spoken for — with a few
    // points of slack so rounding never wraps the row.
    let overhead = 16.0 + c.tag_w + 6.0;
    let digit = fit
        .fit(avail - c.ptt_w - grid_min - gaps - overhead - 4.0)
        .clamp(STRIP_DIGIT_MIN, STRIP_DIGIT_MAX);
    // The box hugs the wider of its rows: the readout above, or the band/mode
    // chip plus the meter at its narrowest below.
    let inner = (c.tag_w + 6.0 + fit.width(digit)).max(c.bm_w + 6.0 + PHONE_SMETER_MIN_W);
    let box_w = inner + 16.0;
    // The buttons take every point the box and the PTT left on the row.
    let grid_w = (avail - box_w - c.ptt_w - gaps - 4.0).max(grid_min);
    let cell = |(n, _): (usize, f32)| (grid_w - (n - 1) as f32 * cell_gap) / n as f32;
    ShortStrip { digit, box_w, box_h, grid_w, cell1_w: cell(c.row1), cell2_w: cell(c.row2) }
}

/// Which menu a chip on a compact strip opens. One list drives both the
/// measuring and the drawing of the row (see [`SdroxideApp::menu_chips`]), so
/// the two cannot come to disagree about what is on it — a chip counted but
/// not drawn, or the reverse, is exactly what breaks a planned row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuChip {
    Rx,
    Vfo,
    Div,
    Sub,
    Rig,
    Tx,
    Disp,
    Sys,
}

impl MenuChip {
    fn label(self) -> &'static str {
        match self {
            Self::Rx => "RX",
            Self::Vfo => "VFO",
            Self::Div => "DIV",
            Self::Sub => "SUB",
            Self::Rig => "RIG",
            Self::Tx => "TX",
            Self::Disp => "DISP",
            Self::Sys => "SYS",
        }
    }
}

/// How the menu chips are drawn: hugging their labels, or stretched to a
/// uniform cell — the phone's own row of buttons, where the row is divided
/// between them instead of being left part empty.
#[derive(Clone, Copy)]
enum ChipFit {
    Hug,
    /// The cell every chip is drawn at, and the label size that fits it
    /// (`None` leaves the style's own size alone).
    Cell(egui::Vec2, Option<f32>),
}

/// The phone strip's tail — the S-meter and the menu chips — planned before
/// either is drawn.
///
/// The chips hug their labels beside the meter wherever the row holds all of
/// them. Where it does not they take a row of their own, stretched to divide
/// it: five buttons across the screen rather than four and a lonely fifth
/// under them. A phone gives the top bar three rows before the waterfall
/// starts paying for them, and a row carrying one chip costs the same height
/// as a row carrying six.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PhoneTail {
    /// The S-meter's width on the row it lands on.
    meter_w: f32,
    /// How much wider than its label each chip that stays beside the meter is
    /// drawn: what the meter could not take of its row — it has a ceiling —
    /// split between them, so the row still reaches the right edge.
    lead_extra: f32,
    /// The menu chips' own row, when they take one.
    grid: Option<MenuGrid>,
}

/// The menu chips' own row: one cell width for all of them, and the label size
/// that fits it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MenuGrid {
    /// The row divided by the chip count, gaps off.
    cell_w: f32,
    /// The size the labels shrink to where the widest of them will not fit a
    /// cell at the style's own; `None` leaves the style's size alone.
    text: Option<f32>,
}

/// The measured widths [`plan_phone_tail`] works from — taken off the live
/// style when the strip is drawn, and given as plain numbers by the layout
/// tests.
struct PhoneChips<'a> {
    /// The chips that stay with the meter — the band/mode chip where the
    /// frequency box could not keep it, and the PTT: how many, and what they
    /// take of the row together with the gap before each.
    lead: (usize, f32),
    /// What each menu chip measures on its own, gaps excluded.
    menu: &'a [f32],
    /// The widest menu label's *text* width at `text_size` — what a label that
    /// has to shrink into its cell is scaled from.
    text_w: f32,
    text_size: f32,
}

/// Plan the phone strip's tail for a row of `row` points with `left` of it
/// still free where the meter is about to be drawn. A free function of
/// measured numbers, like [`plan_short_strip`], so the arithmetic can be
/// tested without an app around it.
///
/// The meter is the elastic one — the bar and trace faces take any width — so
/// it is what gives, down to [`PHONE_SMETER_MIN_W`]. Past that squeezing it
/// buys nothing readable, and the chips are better off with a row of their
/// own than spilling one at a time onto one.
fn plan_phone_tail(row: f32, left: f32, c: &PhoneChips, gap: f32) -> PhoneTail {
    // A few points held back wherever a width is measured against the room for
    // it: one that comes out exactly equal to the space left rounds the wrong
    // way often enough, and the cost of being wrong is the stray row this
    // whole plan exists to save.
    const SLACK: f32 = 6.0;
    let menu_w: f32 = c.menu.iter().map(|w| w + gap).sum();
    let (n_lead, lead_w) = c.lead;
    let holds = |space: f32, beside: f32| space - beside - SLACK >= PHONE_SMETER_MIN_W;
    // Which row the meter lands on: this one, if what is left of it can hold
    // the meter at its narrowest and the chips that must stay beside it; else
    // the fresh row the wrapping layout is about to break onto.
    let space = if holds(left, lead_w) { left } else { row };
    // Do the menu chips fit there too, at the price of squeezing the meter?
    let one_row = holds(space, lead_w + menu_w);
    let beside = if one_row { lead_w + menu_w } else { lead_w };
    let meter_w = (space - beside - SLACK).clamp(PHONE_SMETER_MIN_W, PHONE_SMETER_MAX_W);
    let spare = (space - beside - SLACK - meter_w).max(0.0);
    let grid = (!one_row).then(|| {
        let n = c.menu.len().max(1);
        // The row, divided — but never past twice the widest chip's own width:
        // beyond that the stretch stops reading as a button and starts reading
        // as a mistake, and a phone in landscape has width to burn. The
        // desktop's chip boxes are held to the same factor.
        let widest = c.menu.iter().fold(0.0f32, |a, &b| a.max(b));
        let cell_w = ((row - (n - 1) as f32 * gap) / n as f32).min(CHIP_STRETCH_FACTOR * widest);
        // Cells this size are usually *wider* than the labels asked for — the
        // point is to spend the row rather than waste it. Only where the row
        // cannot afford even that does the text give way.
        let room = cell_w - 2.0 * MENU_TEXT_PAD;
        let text = (c.text_w > room)
            .then(|| (c.text_size * room / c.text_w).max(MENU_TEXT_MIN).min(c.text_size));
        MenuGrid { cell_w, text }
    });
    PhoneTail { meter_w, lead_extra: if n_lead > 0 { spare / n_lead as f32 } else { 0.0 }, grid }
}

/// A box the desktop packer places: its natural (minimum) outer width, how
/// much of a row's slack it absorbs relative to its neighbours, and the widest
/// it may be stretched to before the growth stops looking like anything.
#[derive(Clone, Copy)]
struct StripBox {
    w: f32,
    flex: f32,
    max_w: f32,
}

/// Rig controls do not stretch with their box, so extra width only adds empty space.
fn rig_strip_box(w: f32) -> StripBox {
    StripBox { w, flex: 0.0, max_w: w }
}

/// One planned row of the desktop strip: which boxes landed on it (a
/// contiguous range of the input — the packer never reorders), the width each
/// is drawn at, and any gap justified between neighbours once every box on the
/// row has been stretched to its cap.
struct PlannedRow {
    boxes: std::ops::Range<usize>,
    widths: Vec<f32>,
    extra_gap: f32,
}

struct StripPlan {
    rows: Vec<PlannedRow>,
}

/// The rows greedy first-fit needs for `boxes` in order — the fewest possible
/// when the order is fixed. A lone box "fits" its row by definition, however
/// wide, so the count is always achievable.
fn rows_needed(avail: f32, gap: f32, boxes: &[StripBox]) -> usize {
    let mut rows = 1;
    let mut run = boxes[0].w;
    for b in &boxes[1..] {
        if run + gap + b.w <= avail {
            run += gap + b.w;
        } else {
            rows += 1;
            run = b.w;
        }
    }
    rows
}

fn move_keeps_row_count(avail: f32, gap: f32, boxes: &[StripBox], from: usize, to: usize) -> bool {
    let original_rows = rows_needed(avail, gap, boxes);
    let mut reordered = boxes.to_vec();
    let moved = reordered.remove(from);
    reordered.insert(to, moved);
    rows_needed(avail, gap, &reordered) <= original_rows
}

/// Pack `boxes` — in the order given — into rows of `avail` points with `gap`
/// between neighbours. A free function of measured numbers, like
/// [`plan_short_strip`], so the arithmetic can be tested without an app.
///
/// Fewest rows first, because a row costs the waterfall its height. Among the
/// break points that manage that count, the ones whose leftover can actually
/// be *absorbed* — a row's spare width is only worth having on a row whose
/// boxes can stretch over it, so unabsorbable spare is minimised first and
/// natural balance breaks the ties. Then each row's leftover is fed to its
/// flexible boxes, so the row meets the right edge instead of stopping short
/// of it.
///
/// A box wider than `avail` gets a row of its own and overflows it, exactly as
/// the old wrapping layout would have — reachable only under a forced Desktop
/// layout on a window the desktop tier would never choose itself.
fn plan_top_strip(avail: f32, gap: f32, boxes: &[StripBox]) -> StripPlan {
    plan_top_strip_with_rx_rig(avail, gap, boxes, None)
}

/// Prefer RX at the beginning of a row with the following rig box beside it,
/// without adding rows when that arrangement does not fit.
fn plan_top_strip_with_rx_rig(
    avail: f32,
    gap: f32,
    boxes: &[StripBox],
    rx_rig: Option<(usize, usize)>,
) -> StripPlan {
    let n = boxes.len();
    if n == 0 {
        return StripPlan { rows: Vec::new() };
    }
    let run_w = |r: &std::ops::Range<usize>| {
        boxes[r.clone()].iter().map(|b| b.w).sum::<f32>() + gap * (r.len() - 1) as f32
    };
    let fits = |r: &std::ops::Range<usize>| r.len() == 1 || run_w(r) <= avail;
    let rows = rows_needed(avail, gap, boxes);

    // Every way of placing `rows - 1` breaks among the `n - 1` seams. With at
    // most eight boxes this is at most 128 masks — not worth a cleverer
    // algorithm. After the optional RX/RIG preference, score by how much
    // leftover survives stretching to the caps, then by the raw leftover.
    // The S-meter's infinite cap keeps the first score finite.
    let mut best: Option<((bool, bool, f32, f32), Vec<std::ops::Range<usize>>)> = None;
    for mask in 0u32..(1 << (n - 1)) {
        if mask.count_ones() as usize != rows - 1 {
            continue;
        }
        let mut runs = Vec::with_capacity(rows);
        let mut start = 0;
        for seam in 0..n - 1 {
            if mask & (1 << seam) != 0 {
                runs.push(start..seam + 1);
                start = seam + 1;
            }
        }
        runs.push(start..n);
        if !runs.iter().all(&fits) {
            continue;
        }
        let (mut dead, mut ragged) = (0.0f32, 0.0f32);
        for r in &runs {
            let leftover = (avail - run_w(r)).max(0.0);
            let capacity: f32 = boxes[r.clone()].iter().map(|b| b.max_w - b.w).sum();
            dead += (leftover - capacity).max(0.0).powi(2);
            ragged += leftover.powi(2);
        }
        let separated = rx_rig
            .is_some_and(|(rx, rig)| !runs.iter().any(|r| r.contains(&rx) && r.contains(&rig)));
        let rx_not_first = rx_rig.is_some_and(|(rx, _)| !runs.iter().any(|r| r.start == rx));
        if best.as_ref().is_none_or(|(s, _)| (separated, rx_not_first, dead, ragged) < *s) {
            best = Some(((separated, rx_not_first, dead, ragged), runs));
        }
    }
    let (_, runs) = best.expect("greedy's own partition is always a candidate");

    // Stretch each row edge-to-edge: its leftover goes to the flexible boxes
    // in proportion to their flex, water-filling against each box's cap — a
    // box that hits its cap hands the rest back for the others. Whatever no
    // box can take is justified between them instead. A couple of points are
    // held back so rounding never pushes the last box past the edge.
    let target = avail - 2.0;
    let rows = runs
        .into_iter()
        .map(|r| {
            let idx: Vec<usize> = r.clone().collect();
            let mut widths: Vec<f32> = idx.iter().map(|&i| boxes[i].w).collect();
            let mut leftover = (target - run_w(&r)).max(0.0);
            loop {
                let growable: Vec<usize> = (0..idx.len())
                    .filter(|&j| boxes[idx[j]].flex > 0.0 && widths[j] < boxes[idx[j]].max_w - 0.5)
                    .collect();
                let flex: f32 = growable.iter().map(|&j| boxes[idx[j]].flex).sum();
                if leftover <= 0.5 || flex <= 0.0 {
                    break;
                }
                let pool = leftover;
                for &j in &growable {
                    let share = pool * boxes[idx[j]].flex / flex;
                    let grown = (widths[j] + share).min(boxes[idx[j]].max_w);
                    leftover -= grown - widths[j];
                    widths[j] = grown;
                }
            }
            let extra_gap =
                if r.len() > 1 { leftover.max(0.0) / (r.len() - 1) as f32 } else { 0.0 };
            PlannedRow { boxes: r, widths, extra_gap }
        })
        .collect();
    StripPlan { rows }
}

/// The widest frequency box that still packs the strip into as few rows as
/// the narrowest one would — how the desktop trades digit size for a whole
/// row of strip, and for nothing less. `rest` is every box after the
/// frequency box, in order; the result is `design_w` untouched whenever
/// shrinking wouldn't save a row.
///
/// Greedy row count is monotone in a box's width, so the boundary is found by
/// bisection; the half point stepped back off it keeps the result clear of
/// the exact-fit edge that `plan_top_strip` measures with `<=`.
fn freq_w_for_fewest_rows(
    avail: f32,
    gap: f32,
    design_w: f32,
    min_w: f32,
    rest: &[StripBox],
) -> f32 {
    let rows_with = |w: f32| {
        let mut boxes = Vec::with_capacity(rest.len() + 1);
        boxes.push(StripBox { w, flex: 0.0, max_w: w });
        boxes.extend_from_slice(rest);
        rows_needed(avail, gap, &boxes)
    };
    let fewest = rows_with(min_w);
    if min_w >= design_w || rows_with(design_w) <= fewest {
        return design_w;
    }
    let (mut lo, mut hi) = (min_w, design_w);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if rows_with(mid) <= fewest {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (lo - 0.5).max(min_w)
}

impl SdroxideApp {
    pub(in crate::app) fn top_bar(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        let tier = crate::layout::tier(ui.ctx());
        // The desktop plans its own rows; only the compact strips still lean
        // on a wrapping layout.
        if !tier.compact() {
            self.desktop_strip(ui, cmds);
            return;
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true), |ui| {
            // A tablet-tier window too *short* for even the two stacked
            // compact rows — a 1280x720 panel — gets the single-row strip:
            // everything beside everything, and the height goes to the
            // waterfall. Taller tablet windows keep the stacked layout below,
            // with its full-size readout.
            if crate::layout::short_tablet(ui.ctx()) {
                self.short_strip(ui, cmds);
                return;
            }
            let band_mode_shown = self.freq_module(ui, cmds, tier);
            // The boxes come as menus here: a module reserves its width before
            // it draws, so on a window this narrow it would wrap whole or
            // overflow, and never shrink.
            //
            // The meter is the one thing here that can be any width, so it
            // is what gives: the phone measures the chips that follow it and
            // hands it the rest of the row, and where they cannot all fit
            // beside it they take a stretched row of their own rather than
            // spill one at a time onto one. See [`plan_phone_tail`].
            if tier == crate::layout::Tier::Phone {
                let tail = self.phone_tail(ui, band_mode_shown);
                self.smeter_box(ui, tail.meter_w, PHONE_SMETER_H, true);
                self.menu_bar(ui, cmds, tier, band_mode_shown, Some(tail));
            } else {
                self.smeter_box(ui, SMETER_W, crate::chrome::MODULE_TALL_H, false);
                self.menu_bar(ui, cmds, tier, band_mode_shown, None);
            }
            self.tune_step_row(ui, cmds);
        });
    }

    /// The desktop strip: measure every box, plan balanced rows, then draw
    /// each row stretched to the right edge. See [`plan_top_strip`].
    ///
    /// Widths are measured against the live style (fonts and paddings change
    /// with the tier) and against state — the RX box grows an NFM tone chip,
    /// the TX box a voice-keyer button — so the plan is remade each frame, and
    /// toggling one of those can re-break the rows. The old wrapping layout
    /// reflowed on the same toggles.
    fn desktop_strip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let tier = crate::layout::tier(ui.ctx());
        // Pane-local, not viewport: in split view each radio packs its own
        // strip against its own pane.
        let avail = ui.available_width();
        let gap = ui.spacing().item_spacing.x;
        let fit = ReadoutFit::measure(ui, self.readout_digits());
        // The readout keeps its design size wherever the row can hold it, and
        // shrinks against the full row where it cannot (a forced Desktop
        // layout on a narrow pane) — a box the packer cannot break up any
        // further. The few points of `beside` keep rounding from pushing a
        // full-row box past the edge.
        let mut freq = self.freq_box_plan(ui, &fit, avail, 4.0, tier);

        #[derive(Clone, Copy)]
        enum Kind {
            Freq,
            Smeter,
            VfoRit,
            RxFilter,
            Div,
            Sub,
            Rig,
            Tx,
            Display,
            System,
        }
        let mut boxes: Vec<(Kind, StripBox)> = vec![
            (Kind::Freq, StripBox { w: freq.box_w, flex: 0.0, max_w: freq.box_w }),
            (Kind::Smeter, StripBox { w: SMETER_W, flex: 3.0, max_w: f32::INFINITY }),
            (Kind::VfoRit, {
                let w = self.vfo_rows_w(ui);
                StripBox { w, flex: 1.0, max_w: w + VFO_STRETCH_MAX }
            }),
            (Kind::RxFilter, {
                let w = self.rx_filter_w(ui);
                StripBox { w, flex: 2.0, max_w: w + LEVEL_STRETCH_MAX }
            }),
        ];
        // Only while two aerials are actually being combined — the same rule
        // as the sub receiver below, and for the same two reasons: the box
        // appearing is the confirmation that the filter is running, and a
        // strip is too narrow to carry controls for hardware nobody has.
        if self.has_diversity() {
            let w = div_rows_w(ui);
            boxes.push((Kind::Div, StripBox { w, flex: 1.0, max_w: w + RAIL_STRETCH_MAX }));
        }
        // Only while the sub is running: the module appearing is itself the
        // confirmation that SUB took effect, and it costs strip width that
        // operators who never use it should not have to pay.
        if self.state.sub_rx_enabled {
            boxes.push((
                Kind::Sub,
                StripBox { w: SUB_W, flex: 1.0, max_w: SUB_W + RAIL_STRETCH_MAX },
            ));
        }
        // The transceiver's own switches — the aerial socket and the mains
        // switch — for a radio that has either. On the strip because an
        // operator changes bands and reaches for the other aerial in the same
        // breath, and both were reachable only through Settings (issue #258).
        if self.rig_box_shown() {
            let w = self.rig_rows_w(ui);
            boxes.push((Kind::Rig, rig_strip_box(w)));
        }
        if self.tx_chrome_ok() {
            let w = self.tx_rows_w(ui);
            boxes.push((Kind::Tx, StripBox { w, flex: 2.0, max_w: w + RAIL_STRETCH_MAX }));
        }
        let w = self.display_rows_w(ui);
        boxes.push((Kind::Display, StripBox { w, flex: 1.0, max_w: w * CHIP_STRETCH_FACTOR }));
        let w = system_rows_w(ui, self.has_amp(), self.module_windows_chip_wanted());
        boxes.push((Kind::System, StripBox { w, flex: 1.0, max_w: w * CHIP_STRETCH_FACTOR }));

        // A whole row is worth more than digit size: when the strip packs into
        // fewer rows with the readout at its floor, shrink it just enough to
        // get there. The saved row goes to the waterfall, and the rows that
        // remain come out full rather than one of them nearly empty.
        let overhead = freq.box_w - freq.readout_w;
        let min_w = overhead + fit.width(MIN_DIGIT);
        // On HL2, move TX ahead of RX so RX and the antenna/PA controls can
        // share the next row. Do not spend a row of waterfall to do it.
        if self.state.pa_enable.is_some() {
            let rx = boxes.iter().position(|(kind, _)| matches!(kind, Kind::RxFilter));
            let rig = boxes.iter().position(|(kind, _)| matches!(kind, Kind::Rig));
            let tx = boxes.iter().position(|(kind, _)| matches!(kind, Kind::Tx));
            if let (Some(rx), Some(rig), Some(tx)) = (rx, rig, tx)
                && rig == rx + 1
                && tx > rig
            {
                let mut measured: Vec<_> = boxes.iter().map(|(_, b)| *b).collect();
                measured[0].w = min_w.min(freq.box_w);
                if move_keeps_row_count(avail, gap, &measured, tx, rx) {
                    let tx_box = boxes.remove(tx);
                    boxes.insert(rx, tx_box);
                }
            }
        }
        let rest: Vec<StripBox> = boxes[1..].iter().map(|(_, b)| *b).collect();
        let freq_w = freq_w_for_fewest_rows(avail, gap, freq.box_w, min_w, &rest);
        if freq_w < freq.box_w {
            freq = self.freq_box_plan(ui, &fit, freq_w, 0.0, tier);
            boxes[0].1 = StripBox { w: freq.box_w, flex: 0.0, max_w: freq.box_w };
        }

        let strip_boxes: Vec<_> = boxes.iter().map(|(_, b)| *b).collect();
        let rx_rig = if self.state.pa_enable.is_some() {
            let rx = boxes.iter().position(|(kind, _)| matches!(kind, Kind::RxFilter));
            let rig = boxes.iter().position(|(kind, _)| matches!(kind, Kind::Rig));
            match (rx, rig) {
                (Some(rx), Some(rig)) if rig == rx + 1 => Some((rx, rig)),
                _ => None,
            }
        } else {
            None
        };
        let plan = if rx_rig.is_some() {
            plan_top_strip_with_rx_rig(avail, gap, &strip_boxes, rx_rig)
        } else {
            plan_top_strip(avail, gap, &strip_boxes)
        };
        for row in &plan.rows {
            ui.horizontal(|ui| {
                for (j, i) in row.boxes.clone().enumerate() {
                    if j > 0 && row.extra_gap > 0.0 {
                        ui.add_space(row.extra_gap);
                    }
                    let w = row.widths[j];
                    match boxes[i].0 {
                        Kind::Freq => self.freq_module_at(ui, cmds, &freq),
                        Kind::Smeter => self.smeter_box(ui, w, crate::chrome::MODULE_TALL_H, false),
                        Kind::VfoRit => self.vfo_rit_module(ui, cmds, w),
                        Kind::RxFilter => self.rx_filter_module(ui, cmds, w),
                        Kind::Div => self.div_module(ui, cmds, w),
                        Kind::Sub => self.sub_rx_module(ui, cmds, w),
                        Kind::Rig => self.rig_module(ui, cmds, w),
                        Kind::Tx => self.tx_condensed(ui, cmds, w),
                        Kind::Display => self.display_condensed(ui, cmds, w),
                        Kind::System => self.windows_condensed(ui, w, cmds),
                    }
                }
            });
        }
    }

    /// The menu chips the compact strips carry, in the order they are drawn.
    /// The one list the row is measured from and drawn with, so a chip counted
    /// but not drawn — or the reverse — cannot break the plan around it.
    fn menu_chips(&self, tx_capable: bool) -> Vec<MenuChip> {
        let mut chips = vec![MenuChip::Rx, MenuChip::Vfo];
        // Both of these appear only while what they drive is running: the chip
        // appearing is itself the confirmation.
        if self.has_diversity() {
            chips.push(MenuChip::Div);
        }
        if self.state.sub_rx_enabled {
            chips.push(MenuChip::Sub);
        }
        // Same rule again: only a radio that has an aerial selector or a
        // control-link power switch carries the chip for them.
        if self.rig_box_shown() {
            chips.push(MenuChip::Rig);
        }
        if tx_capable {
            chips.push(MenuChip::Tx);
        }
        chips.extend([MenuChip::Disp, MenuChip::Sys]);
        chips
    }

    /// Whether a menu chip is drawn lit: the state its menu holds, showing
    /// through the closed chip.
    fn menu_chip_lit(&self, chip: MenuChip) -> bool {
        match chip {
            MenuChip::Vfo => self.state.split,
            // Lit while the pair is being combined rather than cancelled: the
            // difference the chip is there to show at a glance.
            MenuChip::Div => self.radio_cfg.as_ref().is_some_and(|c| match c.backend {
                sdroxide_types::Backend::Lime => c.lime.aux.mode == DiversityMode::Combine,
                sdroxide_types::Backend::SdrPlay => c.sdrplay.duo.mode == DiversityMode::Combine,
                _ => false,
            }),
            MenuChip::Sub => true,
            MenuChip::Tx => self.state.tx.tune || self.show_tx_window,
            // Nothing here reads back: the socket is a name rather than an
            // on/off, and a radio that is switched off answers nothing at all.
            MenuChip::Rig | MenuChip::Rx | MenuChip::Disp | MenuChip::Sys => false,
        }
    }

    /// Measure the phone strip's chips against the live style and plan the
    /// meter and the menu row around them — see [`plan_phone_tail`].
    ///
    /// Call this where the meter is about to be drawn and nowhere else: the
    /// plan turns on how much of the current row is still free, and only the
    /// cursor knows that.
    fn phone_tail(&self, ui: &egui::Ui, band_mode_shown: bool) -> PhoneTail {
        let tx_capable = self.tx_chrome_ok();
        let gap = ui.spacing().item_spacing.x;
        let mut lead = (0usize, 0.0f32);
        let mut add_lead = |w: f32| {
            lead.0 += 1;
            lead.1 += w + gap;
        };
        if !band_mode_shown {
            add_lead(crate::chrome::chip_width(ui, &self.band_mode_label(), Some(BAND_MODE_TEXT)));
        }
        if tx_capable {
            add_lead(crate::chrome::chip_width(ui, PTT_LABEL, Some(PTT_TEXT)));
        }
        let font = egui::TextStyle::Button.resolve(ui.style());
        let (mut menu, mut text_w) = (Vec::new(), 0.0f32);
        for chip in self.menu_chips(tx_capable) {
            menu.push(crate::chrome::chip_width(ui, chip.label(), None));
            text_w = text_w.max(crate::chrome::text_width(ui, chip.label(), font.clone()));
        }
        // Not `available_width()`: in a wrapping layout that reports the width
        // of the row this item would wrap *onto*, which is the full row
        // however much of the current one is already spoken for. The cursor is
        // what knows — in landscape the frequency box has taken part of it.
        let row = ui.max_rect().width();
        let left = row - (ui.cursor().min.x - ui.max_rect().min.x).max(0.0);
        let chips = PhoneChips { lead, menu: &menu, text_w, text_size: font.size };
        plan_phone_tail(row, left, &chips, gap)
    }

    /// The strip a short tablet-tier window wears: everything on one row.
    ///
    /// The VFO box — a type-in readout over an S-meter bar — then PTT at
    /// thumb size, then the menu buttons in two rows (RX and VFO above; TX,
    /// DISP and SYS below) stretched to the edge of the screen. On a screen
    /// under [`crate::layout::SHORT_H`] it stands in for the stacked tablet
    /// rows — a full-width frequency box above the meter and the menu chips —
    /// which would cost a 720 pt screen a quarter of its height before the
    /// waterfall got any.
    fn short_strip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let tx_capable = self.tx_chrome_ok();
        let sub = self.state.sub_rx_enabled;
        let div = self.has_diversity();
        let rig = self.rig_box_shown();
        let gap = ui.spacing().item_spacing.x;
        let chip_h = crate::chrome::chip_height(ui, None);
        let fit = ReadoutFit::measure(ui, self.readout_digits());

        let active = self.state.active_vfo;
        let tag = match active {
            Vfo::A => "A",
            Vfo::B => "B",
        };
        let tag_w = crate::chrome::text_width(ui, tag, egui::FontId::proportional(13.0));
        let bm_w = crate::chrome::chip_width(ui, &self.band_mode_label(), Some(BAND_MODE_TEXT));
        let ptt_w = if tx_capable {
            crate::chrome::chip_width(ui, "PTT", Some(STRIP_PTT_TEXT)) + 14.0
        } else {
            0.0
        };
        let widest = |labels: &[&str]| {
            labels.iter().map(|l| crate::chrome::chip_width(ui, l, None)).fold(0.0, f32::max)
        };
        let chips = StripChips {
            chip_h,
            tag_w,
            bm_w,
            ptt_w,
            row1: {
                // The same list the row below is drawn from, in the same
                // order: a chip counted but not drawn — or the reverse —
                // breaks the plan around it.
                let mut r1 = vec!["RX", "VFO"];
                if div {
                    r1.push("DIV");
                }
                if sub {
                    r1.push("SUB");
                }
                if rig {
                    r1.push("RIG");
                }
                (r1.len(), widest(&r1))
            },
            row2: if tx_capable {
                (3, widest(&["TX", "DISP", "SYS"]))
            } else {
                (2, widest(&["DISP", "SYS"]))
            },
        };
        let plan = plan_short_strip(ui.available_width(), &fit, &chips, gap, gap);

        // The VFO box. The A/B selector and the other VFO's frequency are in
        // the VFO menu (see [`Self::vfo_menu`]); the box shows which VFO the
        // dial is, the dial itself, and — under it — the band/mode chip beside
        // the meter.
        crate::chrome::module_bare_h(ui, plan.box_w, plan.box_h, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 3.0);
                ui.horizontal(|ui| {
                    let (shown, ink, offset) = self.readout();
                    ui.label(
                        RichText::new(tag)
                            .size(13.0)
                            .strong()
                            .color(ink.unwrap_or_else(crate::theme::CYAN)),
                    );
                    if let Some(hz) = freq_display::show_typed(
                        ui,
                        crate::layout::salted_id(ui.ctx(), "main-freq"),
                        shown,
                        plan.digit,
                        ink,
                        self.readout_digits(),
                    ) {
                        cmds.push(Command::SetVfo { vfo: active, hz: hz - offset });
                    }
                });
                let meter_h = ui.available_height();
                ui.horizontal(|ui| {
                    self.band_mode_button(ui, cmds);
                    // The meter takes whatever width the chip left and
                    // whatever height the readout did. Bar or trace only — a
                    // strip this shape cannot hold the needle's arc, see
                    // [`smeter::SmeterStyle::compact`].
                    let style = self.ui_settings.smeter_style;
                    let mut trace = self.smeter_trace();
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), meter_h),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            let snr = self.smeter_snr();
                            let shown = style.compact();
                            let hover = smeter_hover(
                                tr!(
                                    "topbar-smeter-hover",
                                    reading = smeter::hover_text(self.meters.as_ref()),
                                    faces = tr!("topbar-bar-trace")
                                ),
                                shown,
                            );
                            let resp = smeter::show(
                                ui,
                                self.meters.as_ref(),
                                shown,
                                smeter::TraceOpts::of(&self.ui_settings),
                                snr.as_ref(),
                                self.smeter_power_full_scale_w(),
                            )
                            .on_hover_text(hover);
                            if resp.clicked() {
                                self.set_smeter_style(style.next_compact_with(snr.is_some()));
                            }
                            if shown == sdroxide_types::SmeterStyle::Trace {
                                smeter_trace_menu(&resp, &mut trace);
                            }
                        },
                    );
                    self.set_smeter_trace(trace);
                });
            });
        });

        if tx_capable {
            let resp = crate::chrome::chip_hold_sized(
                ui,
                self.state.tx.ptt_on(),
                RichText::new("PTT").size(STRIP_PTT_TEXT).strong(),
                crate::theme::ALERT(),
                Color32::WHITE,
                egui::vec2(ptt_w, plan.box_h),
            )
            .on_hover_text(PTT_HOLD_HINT);
            self.apply_held_ptt(&resp, cmds);
        }

        // The menu buttons, stretched over the rest of the row.
        ui.allocate_ui_with_layout(
            egui::vec2(plan.grid_w, plan.box_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(gap, STRIP_ROW_GAP);
                let cell1 = egui::vec2(plan.cell1_w, chip_h);
                ui.horizontal(|ui| {
                    let btn = crate::chrome::chip_sized(ui, false, "RX", cell1);
                    self.rx_menu(ui, btn, cmds);
                    let btn = crate::chrome::chip_sized(ui, self.state.split, "VFO", cell1);
                    self.vfo_menu(ui, btn, cmds, true);
                    if div {
                        let lit = self.menu_chip_lit(MenuChip::Div);
                        let btn = crate::chrome::chip_sized(ui, lit, "DIV", cell1);
                        self.div_menu(ui, btn, cmds);
                    }
                    if sub {
                        let btn = crate::chrome::chip_sized(ui, true, "SUB", cell1);
                        self.sub_menu(ui, btn, cmds);
                    }
                    if rig {
                        let btn = crate::chrome::chip_sized(ui, false, "RIG", cell1);
                        self.rig_menu(ui, btn, cmds);
                    }
                });
                let cell2 = egui::vec2(plan.cell2_w, chip_h);
                ui.horizontal(|ui| {
                    if tx_capable {
                        let lit = self.state.tx.tune || self.show_tx_window;
                        let btn = crate::chrome::chip_sized(ui, lit, "TX", cell2);
                        self.tx_menu(btn);
                    }
                    let btn = crate::chrome::chip_sized(ui, false, "DISP", cell2);
                    self.disp_menu(ui, btn, cmds);
                    let btn = crate::chrome::chip_sized(ui, false, "SYS", cell2);
                    self.sys_menu(ui, btn, cmds);
                });
            },
        );
    }

    /// The compact control strip: PTT under a thumb, and one menu chip per
    /// control box the layout gave up.
    ///
    /// `band_mode_shown` says whether the frequency box could afford the
    /// band/mode chip; when it could not, this row carries it instead. `tail`
    /// is the phone's plan for the row — how much wider than their labels the
    /// chips beside the meter are drawn, and whether the menu chips take a
    /// stretched row of their own; the tablet passes `None` and every chip
    /// hugs its label.
    fn menu_bar(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        tier: crate::layout::Tier,
        band_mode_shown: bool,
        tail: Option<PhoneTail>,
    ) {
        let tx_capable = self.tx_chrome_ok();
        let extra = tail.map_or(0.0, |t| t.lead_extra);
        if !band_mode_shown {
            self.band_mode_chip(ui, cmds, extra);
        }
        if tx_capable {
            self.held_ptt(ui, cmds, extra);
        }
        let chips = self.menu_chips(tx_capable);
        let Some(grid) = tail.and_then(|t| t.grid) else {
            self.menu_chip_row(ui, cmds, tier, &chips, ChipFit::Hug);
            return;
        };
        // A row of their own, taken whole: a wrapping layout gives an item
        // wider than the space left a fresh row, so allocating the width the
        // cells add up to is what breaks the row — and, once they are on it,
        // what stops the layout breaking it again under them.
        let h = crate::chrome::chip_height(ui, None);
        let n = chips.len() as f32;
        let w = n * grid.cell_w + (n - 1.0) * ui.spacing().item_spacing.x;
        ui.allocate_ui_with_layout(
            egui::vec2(w, h),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                let fit = ChipFit::Cell(egui::vec2(grid.cell_w, h), grid.text);
                self.menu_chip_row(ui, cmds, tier, &chips, fit);
            },
        );
    }

    /// A row of finger-sized tuning buttons across the bottom of a touched
    /// strip: step down, the step itself, step up.
    ///
    /// A touched client has none of the three ways a desktop tunes. There is no
    /// wheel, so the readout's per-digit scroll is unreachable; the panadapter
    /// is tuned by tapping it, and landing on a station 3 kHz from the one on
    /// screen is a gesture nobody makes twice; and typing the whole frequency
    /// in to move one channel is not tuning, it is data entry. So a phone had no
    /// way to move a known step at all, which is what an operator working down a
    /// band actually does (issue #380).
    ///
    /// Whole steps from where the dial *is*, not rounded to a multiple of the
    /// step: an operator on 7.183 stepping by 1 kHz means 7.184, and a control
    /// that silently moved them to 7.184 from 7.183.5 would be a second,
    /// invisible edit. The band edges are the engine's business, as they are
    /// for every other route to the dial.
    fn tune_step_row(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        if !self.ui_settings.tune_step_buttons {
            return;
        }
        let step = self.ui_settings.tune_step_hz;
        let label = self.ui_settings.tune_step_label();
        let h = crate::chrome::chip_height(ui, None);
        let gap = ui.spacing().item_spacing.x;
        // The row, divided in three. The *container's* width rather than what
        // is left of the current one: allocating more than the row has left is
        // what makes the wrapping layout break a fresh line for it instead of
        // squeezing it in beside the menu chips.
        let w = ui.max_rect().width().max(120.0);
        let cell = ((w - 2.0 * gap) / 3.0).max(36.0);
        let mut moved = 0.0f64;
        let mut cycle = false;
        ui.allocate_ui_with_layout(
            egui::vec2(w, h),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                let size = egui::vec2(cell, h);
                if crate::chrome::chip_sized(ui, false, RichText::new("−").strong(), size)
                    .on_hover_text(tr!("topbar-step-down", step = label.to_string()))
                    .clicked()
                {
                    moved = -step;
                }
                if crate::chrome::chip_sized(ui, false, RichText::new(&label).strong(), size)
                    .on_hover_text(tr!("topbar-how-far-one-press-moves"))
                    .clicked()
                {
                    cycle = true;
                }
                if crate::chrome::chip_sized(ui, false, RichText::new("+").strong(), size)
                    .on_hover_text(tr!("topbar-step-up", step = label.to_string()))
                    .clicked()
                {
                    moved = step;
                }
            },
        );
        if cycle {
            self.ui_settings.tune_step_hz = self.ui_settings.next_tune_step();
            crate::app::persist::persist_ui_settings(&self.ui_settings);
        }
        if moved != 0.0 {
            let vfo = self.state.active_vfo;
            let hz = stepped_hz(
                self.state.active_freq_hz(),
                moved,
                self.ui_settings.tune_step_round_first,
            );
            cmds.push(Command::SetVfo { vfo, hz });
        }
    }

    /// Draw the menu chips, each dressed with the menu it opens. `fit` decides
    /// whether they hug their labels or divide a row between them.
    fn menu_chip_row(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        tier: crate::layout::Tier,
        chips: &[MenuChip],
        fit: ChipFit,
    ) {
        for &chip in chips {
            let lit = self.menu_chip_lit(chip);
            let btn = match fit {
                ChipFit::Hug => crate::chrome::chip(ui, lit, chip.label()),
                ChipFit::Cell(size, text) => {
                    let label = RichText::new(chip.label());
                    let label = match text {
                        Some(pt) => label.size(pt),
                        None => label,
                    };
                    crate::chrome::chip_sized(ui, lit, label, size)
                }
            };
            match chip {
                MenuChip::Rx => self.rx_menu(ui, btn, cmds),
                // The tablet's full frequency box already carries the A/B
                // selector and the other VFO's frequency; the phone box shows
                // only a tag, so its VFO menu carries them instead.
                MenuChip::Vfo => self.vfo_menu(ui, btn, cmds, tier == crate::layout::Tier::Phone),
                MenuChip::Div => self.div_menu(ui, btn, cmds),
                MenuChip::Sub => self.sub_menu(ui, btn, cmds),
                MenuChip::Rig => self.rig_menu(ui, btn, cmds),
                MenuChip::Tx => self.tx_menu(btn),
                MenuChip::Disp => self.disp_menu(ui, btn, cmds),
                MenuChip::Sys => self.sys_menu(ui, btn, cmds),
            }
        }
    }

    /// The RX menu: the receiver and filter/noise controls. Takes the chip it
    /// hangs off — the phone's hugging chip or the tablet's stretched one —
    /// and dresses it with its hover text, so the two strips cannot drift.
    fn rx_menu(&mut self, ui: &mut egui::Ui, btn: egui::Response, cmds: &mut Vec<Command>) {
        let btn = btn.on_hover_text(tr!("topbar-volume-gain-agc-squelch-noise"));
        crate::chrome::menu_popup(ui, &btn, |ui| {
            crate::chrome::menu_caption(ui, &tr!("topbar-receiver"));
            self.rx_controls(ui, cmds, true);
        });
    }

    /// The VFO menu: the utility chips and the RIT/XIT offsets.
    ///
    /// With `selector`, the A/B chips and the other VFO's frequency lead it —
    /// for the layouts whose frequency box shows only which VFO is being
    /// tuned (the phone box, the short strip). The tablet's full box already
    /// carries both, and would show them twice.
    fn vfo_menu(
        &mut self,
        ui: &mut egui::Ui,
        btn: egui::Response,
        cmds: &mut Vec<Command>,
        selector: bool,
    ) {
        let btn = btn.on_hover_text(tr!("topbar-vfo-b-split-rit-xit"));
        crate::chrome::menu_popup(ui, &btn, |ui| {
            self.link_menu_row(ui);
            if selector {
                crate::chrome::menu_caption(ui, "VFO");
                let active = self.state.active_vfo;
                ui.horizontal(|ui| {
                    vfo_ab_chips(ui, active, cmds);
                    ui.label(
                        RichText::new(self.inactive_vfo_label())
                            .monospace()
                            .size(12.0)
                            .color(crate::theme::gray(120)),
                    );
                });
            }
            crate::chrome::menu_caption(ui, &tr!("topbar-tuning"));
            self.vfo_controls(ui, cmds, true);
        });
    }

    /// The DIV menu, shown only while two aerials are being combined.
    fn div_menu(&mut self, ui: &mut egui::Ui, btn: egui::Response, cmds: &mut Vec<Command>) {
        let btn = btn.on_hover_text(tr!("topbar-diversity-filter-which-way-combines"));
        crate::chrome::menu_popup(ui, &btn, |ui| {
            crate::chrome::menu_caption(ui, &tr!("topbar-diversity"));
            self.div_controls(ui, cmds, true);
        });
    }

    /// The SUB menu, shown only while the second receiver runs.
    fn sub_menu(&mut self, ui: &mut egui::Ui, btn: egui::Response, cmds: &mut Vec<Command>) {
        let btn = btn.on_hover_text(tr!("topbar-second-receiver-s-frequency-mode"));
        crate::chrome::menu_popup(ui, &btn, |ui| {
            crate::chrome::menu_caption(ui, &tr!("topbar-sub-receiver"));
            self.sub_controls(ui, cmds, true, 0.0);
        });
    }

    /// The RIG menu, shown only on a radio with an aerial selector or a power
    /// switch this end can reach.
    fn rig_menu(&mut self, ui: &mut egui::Ui, btn: egui::Response, cmds: &mut Vec<Command>) {
        let btn = btn.on_hover_text(tr!("topbar-transceiver-s-own-aerial-socket"));
        crate::chrome::menu_popup(ui, &btn, |ui| {
            crate::chrome::menu_caption(ui, &tr!("topbar-radio"));
            self.rig_controls(ui, cmds, true);
        });
    }

    /// The TX chip: opens and closes the TRANSMIT window — tune, the voice
    /// keyer, and the drive and mic levels.
    ///
    /// A window rather than the drop-down the other menu chips open, because
    /// the drop-down hangs from the chip straight over the S-meter, and the
    /// S-meter is exactly what an operator is watching while they set drive
    /// and tune (issue #525). A window can be dragged clear of it, and stays
    /// open through an over instead of closing at the first click elsewhere.
    fn tx_menu(&mut self, btn: egui::Response) {
        let btn = btn.on_hover_text(tr!("topbar-tune-voice-keyer-drive-mic"));
        if btn.clicked() {
            self.show_tx_window = !self.show_tx_window;
        }
    }

    /// The TRANSMIT window the TX chip opens. See [`Self::tx_menu`].
    pub(in crate::app) fn tx_window(&mut self, ctx: &egui::Context, cmds: &mut Vec<Command>) {
        if !self.show_tx_window {
            return;
        }
        let mut open = self.show_tx_window;
        let resp = egui::Window::new(tr!("topbar-transmit"))
            .id(crate::layout::salted_id(ctx, "TRANSMIT"))
            .open(&mut open)
            .frame(crate::chrome::window_frame())
            .resizable(false)
            .collapsible(true)
            .show(ctx, |ui| {
                crate::chrome::window_body_bg(ui);
                // PTT is on the strip already; TUNE rides with the levels it
                // is set up with.
                self.tx_controls(ui, cmds, true);
                ui.horizontal(|ui| {
                    let tx = self.state.tx;
                    if crate::chrome::chip_accent(
                        ui,
                        tx.tune && !tx.two_tone,
                        RichText::new(tr!("topbar-tune")).size(15.0),
                        crate::theme::YELLOW(),
                        crate::theme::INK_ON_CYAN(),
                    )
                    .clicked()
                    {
                        tune_clicked(tx, false, cmds);
                    }
                    self.tx_two_tone_chip(ui, cmds);
                });
            });
        if let Some(r) = &resp {
            crate::chrome::paint_window_border(ctx, &r.response);
        }
        self.show_tx_window = open;
    }

    /// The DISP menu: waterfall, spectrum and skimmer controls.
    fn disp_menu(&mut self, ui: &mut egui::Ui, btn: egui::Response, cmds: &mut Vec<Command>) {
        let btn = btn.on_hover_text(tr!("topbar-panadapter-two-layers-their-speeds"));
        crate::chrome::menu_popup(ui, &btn, |ui| {
            crate::chrome::menu_caption(ui, &tr!("topbar-display"));
            self.display_controls(ui, cmds, true);
        });
    }

    /// The SYS menu: the window buttons.
    fn sys_menu(&mut self, ui: &mut egui::Ui, btn: egui::Response, cmds: &mut Vec<Command>) {
        let btn = btn.on_hover_text(tr!("topbar-logbook-spots-awards-memories-scanner"));
        crate::chrome::menu_popup(ui, &btn, |ui| {
            crate::chrome::menu_caption(ui, &tr!("topbar-system"));
            self.windows_controls(ui, true, cmds);
        });
    }

    /// PTT on a compact layout: pressed to talk, clicked to latch.
    ///
    /// A press keys the transmitter either way, and what happens when it is let
    /// go depends on what did the letting go. A **finger** always unkeys:
    /// a latching chip an inch from a pannable waterfall is one mis-tap away
    /// from a transmitter left on with nobody watching, and letting go always
    /// dropping it is also what covers the browser taking the touch away
    /// because the tab went to the background — which arrives here as the
    /// pointer simply no longer being down on the chip. A **mouse click**
    /// latches it on, and the next press lets go, exactly as the desktop
    /// strip's chip does.
    ///
    /// The mouse half is not a softening of the rule above; it is the rule
    /// applied to the thing it was aimed at. The compact tiers are not only
    /// touchscreens — `Auto` picks Tablet for any window under 1400 pt wide,
    /// and an operator may force one outright — so hold-to-talk keyed off the
    /// tier alone took the latching PTT away from a mouse on a 1280-wide
    /// desktop that the same mouse has at 1440, and left no way at all to hold
    /// a long over without holding the button down for it.
    ///
    /// `extra` widens it past its label — its share of what the S-meter beside
    /// it could not take of the row.
    fn held_ptt(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, extra: f32) {
        let label = RichText::new(PTT_LABEL).size(PTT_TEXT).strong();
        let (fill, ink) = (crate::theme::ALERT(), Color32::WHITE);
        let resp = if extra > 0.5 {
            let w = crate::chrome::chip_width(ui, PTT_LABEL, Some(PTT_TEXT)) + extra;
            let h = crate::chrome::chip_height(ui, Some(PTT_TEXT));
            let size = egui::vec2(w, h);
            crate::chrome::chip_hold_sized(ui, self.state.tx.ptt_on(), label, fill, ink, size)
        } else {
            crate::chrome::chip_hold(ui, self.state.tx.ptt_on(), label, fill, ink)
        }
        .on_hover_text(PTT_HOLD_HINT);
        self.apply_held_ptt(&resp, cmds);
    }

    /// Key or unkey from the compact PTT chip's response — see [`PttPress`],
    /// which is where the decision itself lives.
    fn apply_held_ptt(&mut self, resp: &egui::Response, cmds: &mut Vec<Command>) {
        let down = self.ptt.still_down(
            resp.is_pointer_button_down_on(),
            resp.ctx.input(|i| i.pointer.primary_down()),
        );
        // Against our own last edge, not the engine's echo: the echo lags a
        // round trip, and comparing to it would re-send the same command every
        // frame until it caught up.
        if down == self.ptt.pressed() {
            return;
        }
        // Asked at the press and remembered by `PttPress::Keying`: by the time
        // the finger lifts there are no touches left to ask about.
        let touch = down && resp.ctx.input(|i| i.any_touches());
        let (next, cmd) = self.ptt.on_pointer(down, touch, resp.clicked());
        self.ptt = next;
        if let Some(on) = cmd {
            cmds.push(Command::SetPtt(on));
        }
    }

    /// How many digit columns the frequency readout needs: [`freq_display::DIGITS`]
    /// on every radio this program reaches on its own, one more
    /// ([`freq_display::DIGITS_EXT`]) once its published receive range —
    /// already shifted by whatever converter/LNB offset is configured, see
    /// `shift_caps` — reaches 10 GHz or past it. A QO-100 station is the case
    /// this exists for: without it, the dial reading 10489.750 MHz has no
    /// column for the leading "1" and silently shows "0489.750.000" instead.
    ///
    /// Read from the live capabilities rather than the offset alone, so a
    /// receiver that reaches 10 GHz on its own hardware (a wideband direct
    /// sampler, a paired panadapter) gets the same extra column without
    /// needing a converter to ask for it.
    ///
    /// The published range is not the only tell, though: a SoapySDR driver
    /// that never implemented `getFrequencyRange` publishes an empty list, so
    /// a 3-cm LNB station driven through one would still truncate its
    /// 10489.750 MHz dial. So the configured converter offset and the dial
    /// itself each earn the column on their own — the offset so the column is
    /// there *before* the operator tunes up rather than appearing mid-digit.
    fn readout_digits(&self) -> u32 {
        let range_reaches_10ghz =
            self.caps.as_ref().is_some_and(|c| c.freq_ranges_rx.iter().any(|&(_, hi)| hi >= 1e10));
        let converter_offset_hz =
            self.radio_cfg.as_ref().map(|c| c.converter_offset_hz).unwrap_or(0.0);
        readout_digit_count(range_reaches_10ghz, converter_offset_hz, self.state.active_freq_hz())
    }

    /// The VFO frequency controls (A/B select + big readout + the inactive
    /// VFO's frequency) in a label-less box, always the first module.
    ///
    /// On a compact layout the box gives up its side columns instead of being
    /// clipped: the A/B selector and the inactive VFO's frequency move to the
    /// VFO menu, and the digits shrink to whatever the row can actually spare.
    /// Returns whether the band/mode chip found room here — when it did not,
    /// the menu row shows it instead, so it is never simply lost.
    fn freq_module(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        tier: crate::layout::Tier,
    ) -> bool {
        let fit = ReadoutFit::measure(ui, self.readout_digits());
        if tier == crate::layout::Tier::Phone {
            return self.freq_module_compact(ui, cmds, &fit);
        }
        // Wide enough for the full box: size the digits to their design size,
        // dropping only as far as the row makes necessary. The S-meter is the
        // one thing that has to stay on this row with them — a tablet in
        // portrait has just enough width for both if the digits give a little.
        // The few extra points of slack keep a readout that comes out exactly
        // the width of the space left from rounding its way onto the next row.
        let plan = self.freq_box_plan(ui, &fit, ui.available_width(), SMETER_W + 8.0 + 4.0, tier);
        self.freq_module_at(ui, cmds, &plan);
        true
    }

    /// The frequency box's measured geometry: the digit size the width budget
    /// buys, the measured side-column widths, and the outer width the box will
    /// reserve. `beside` is width that must stay free of the same `avail` —
    /// the tablet keeps the S-meter beside the readout; the desktop packer,
    /// which breaks rows itself, passes only a few points of rounding slack.
    fn freq_box_plan(
        &self,
        ui: &egui::Ui,
        fit: &ReadoutFit,
        avail: f32,
        beside: f32,
        tier: crate::layout::Tier,
    ) -> FreqBoxPlan {
        // Both side columns are measured rather than assumed. Their design
        // widths hold for a desktop, but a touched layout pads every chip out
        // past them — and a column reserved too narrow does not clip, it
        // overflows the box, which is what would push the meter onto a row of
        // its own on a tablet in portrait.
        let ab_w = AB_W.max(2.0 * crate::chrome::chip_width(ui, "A", Some(15.0)) + 6.0);
        let right_w = RIGHT_W
            .max(crate::chrome::chip_width(ui, &self.band_mode_label(), Some(BAND_MODE_TEXT)))
            .max(crate::chrome::text_width(
                ui,
                &self.inactive_vfo_label(),
                egui::FontId::monospace(12.0),
            ));
        let overhead = ab_w + right_w + 38.0; // side columns, gaps, box margins
        let size = fit.fit(avail - overhead - beside).clamp(MIN_DIGIT, tier.digit_cap());
        let (readout_w, readout_h) = (fit.width(size), fit.height(size));
        // The box still hugs its contents: that keeps the right column against
        // the box edge (no empty space) and lets the readout be centred
        // vertically by exact geometry rather than a fragile layout hint.
        let box_w = 8.0 + ab_w + 10.0 + readout_w + 12.0 + right_w + 8.0;
        FreqBoxPlan { size, ab_w, right_w, readout_w, readout_h, box_w }
    }

    /// Draw the frequency box to a pre-measured [`FreqBoxPlan`].
    fn freq_module_at(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, plan: &FreqBoxPlan) {
        let &FreqBoxPlan { size, ab_w, right_w, readout_w, readout_h, box_w } = plan;
        crate::chrome::module_bare_h(ui, box_w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0; // control every gap explicitly
            let active = self.state.active_vfo;
            let full_h = ui.available_height();

            // VFO A/B selector, vertically centred in the full box height —
            // with sdroxide's link switch stacked above it where this station
            // holds the switch and the box has room for both rows. Where it has
            // not — the touched tiers, whose chips are half again as tall — the
            // VFO menu carries the same switch instead, and the two ask
            // [`Self::stacked_link`] so they cannot both answer yes.
            let ab_h = crate::chrome::chip_height(ui, Some(15.0));
            let power_h = crate::chrome::chip_height(ui, Some(LINK_TEXT));
            if let Some(on) = self.stacked_link(ui) {
                ui.allocate_ui_with_layout(
                    egui::vec2(ab_w, full_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        ui.add_space(((full_h - power_h - LINK_GAP - ab_h) / 2.0).max(0.0));
                        // As wide as the A/B pair under it: the two rows read
                        // as one block, and the symbol earns a target worth
                        // clicking instead of a chip hugging a glyph.
                        let pair_w = 2.0 * crate::chrome::chip_width(ui, "A", Some(15.0)) + 6.0;
                        ui.horizontal(|ui| {
                            self.link_chip(ui, on, egui::vec2(pair_w, power_h));
                        });
                        ui.add_space(LINK_GAP);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            vfo_ab_chips(ui, active, cmds);
                        });
                    },
                );
            } else {
                ui.allocate_ui_with_layout(
                    egui::vec2(ab_w, full_h),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        vfo_ab_chips(ui, active, cmds);
                    },
                );
            }
            ui.add_space(10.0);

            // Big frequency readout, centred vertically by measured height.
            // On the air through a repeater it is the transmit frequency — see
            // [`Self::readout`].
            let (shown, ink, offset) = self.readout();
            let mut edit = freq_display::Edit::default();
            let readout = ui.allocate_ui_with_layout(
                egui::vec2(readout_w, full_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.add_space(((full_h - readout_h) / 2.0).max(0.0));
                    edit = freq_display::show(
                        ui,
                        crate::layout::salted_id(ui.ctx(), "main-freq"),
                        shown,
                        self.input.cfg.wheel,
                        size,
                        ink,
                        self.readout_digits(),
                    );
                },
            );
            // When the VFO sits exactly on a stored memory, say which one.
            // Painted rather than laid out, so the readout never shifts as it
            // appears — anchored to the bottom of the box, not the digit row
            // (`readout.response.rect` is the *used* rect, which ends at the
            // digits), so it clears their ink instead of hugging the baseline.
            if let Some(name) = self.memory_name_at_vfo() {
                let r = readout.response.rect;
                ui.painter().text(
                    egui::pos2(r.left(), r.top() + full_h),
                    egui::Align2::LEFT_BOTTOM,
                    name,
                    egui::FontId::proportional(10.0),
                    crate::theme::CYAN_DIM(),
                );
            }
            if let Some(hz) = edit.hz {
                cmds.push(Command::SetVfo { vfo: active, hz: hz - offset });
            }
            // A right-clicked digit becomes the wheel's tune step — the same
            // setting Settings → Controls edits, saved the same way.
            if let Some(step) = edit.step_hz
                && step != self.input.cfg.wheel.tune_step_hz
            {
                self.input.cfg.wheel.tune_step_hz = step;
                self.input.persist();
            }
            ui.add_space(12.0);

            // Right column: inactive VFO frequency anchored top-right, band/mode
            // selector anchored bottom-right, hard against the box edge.
            let inactive = self.inactive_vfo_label();
            ui.allocate_ui_with_layout(
                egui::vec2(right_w, full_h),
                egui::Layout::top_down(egui::Align::Max),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(
                        RichText::new(inactive)
                            .monospace()
                            .size(12.0)
                            .color(crate::theme::gray(120)),
                    );
                    // Push the band/mode chip to the bottom of the column by
                    // its measured height. A literal here would leave the
                    // column taller than the box on a touched layout, where a
                    // chip is half again as tall — and a box that outgrows
                    // `MODULE_TALL_H` no longer lines up with the S-meter.
                    let pad = (ui.available_height() - band_mode_h(ui)).max(0.0);
                    ui.add_space(pad);
                    self.band_mode_button(ui, cmds);
                },
            );
        });
    }

    /// Whether the frequency box stacks the link switch above the A/B pair —
    /// and where the switch stands if it does.
    ///
    /// Measured against the live style rather than assumed by tier, so a
    /// roomier chip cannot silently overflow the box; and asked in both places
    /// that could draw the switch — the box, and the VFO menu that carries it
    /// for the layouts whose box has no room — so it can never come out in
    /// both at once, or in neither.
    fn stacked_link(&self, ui: &egui::Ui) -> Option<bool> {
        let rows = crate::chrome::chip_height(ui, Some(15.0))
            + LINK_GAP
            + crate::chrome::chip_height(ui, Some(LINK_TEXT));
        self.own_link_state()
            .filter(|_| rows <= crate::chrome::module_content_h(crate::chrome::MODULE_TALL_H))
    }

    /// The link switch as the VFO menu carries it, for the compact strips
    /// whose frequency box had no room to stack it — which is every touched
    /// tier. The menu is the A/B selector's other home, so it is where the
    /// switch that sits above that selector belongs.
    ///
    /// Spelled out in words beside the symbol, unlike the box's: a menu has
    /// the width for it, and a finger gets no hover text to read the symbol
    /// by. Without this a single-radio touch layout — a phone browser on a
    /// headless station, most of all — has nowhere at all to switch its radio:
    /// there is no tab strip with one radio, and the settings roster leaves
    /// the switch off for the same reason.
    fn link_menu_row(&mut self, ui: &mut egui::Ui) {
        let Some(on) = self.own_link_state().filter(|_| self.stacked_link(ui).is_none()) else {
            return;
        };
        crate::chrome::menu_caption(ui, &tr!("topbar-radio"));
        ui.horizontal(|ui| {
            let h = crate::chrome::chip_height(ui, Some(LINK_TEXT));
            self.link_chip(ui, on, egui::vec2(2.0 * h, h));
            let label = if on { tr!("topbar-linked") } else { tr!("topbar-not-linked") };
            ui.label(RichText::new(label).size(12.5).color(crate::theme::gray(160)));
        });
    }

    /// sdroxide's link switch, above the A/B selector: the same switch this
    /// radio's tab on the strip carries, wired to the same shell request, so
    /// the two can never disagree. Having it on the main window is what lets a
    /// *single*-radio session — which has no strip, and whose settings roster
    /// offers no switch — put its radio down and pick it back up.
    fn link_chip(&mut self, ui: &mut egui::Ui, on: bool, size: egui::Vec2) {
        let chip = crate::chrome::chip_link(ui, on, size);
        let tip = if on { crate::chrome::LINK_CLOSE_TIP } else { crate::chrome::LINK_OPEN_TIP };
        if chip.on_hover_text(tip).clicked() {
            self.radio_tab_requests
                .push(crate::app::RadioTabRequest::Power { id: self.radio_id, on: !on });
        }
    }

    /// The frequency box for a phone: which VFO is being tuned, the digits, and
    /// the band/mode chip if it fits.
    ///
    /// The A/B chips and the inactive VFO's frequency are in the VFO menu
    /// instead. At this width they cost more than the digits can spare, and a
    /// readout too small to read is worse than a selector one tap away. The
    /// readout is the type-in kind: at this size a fingertip covers three
    /// digits, so per-digit tuning would be a lottery.
    fn freq_module_compact(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        fit: &ReadoutFit,
    ) -> bool {
        let active = self.state.active_vfo;
        let tag = match active {
            Vfo::A => "A",
            Vfo::B => "B",
        };
        let tag_w = ui
            .painter()
            .layout_no_wrap(tag.to_owned(), egui::FontId::proportional(13.0), Color32::WHITE)
            .size()
            .x;

        // What the band/mode chip would cost, measured rather than guessed: its
        // label runs from "20m · USB" to "160m · DIGU" and the chip's padding
        // grows with the touch style.
        let bm_label = self.band_mode_label();
        let bm_w = ui
            .painter()
            .layout_no_wrap(bm_label, egui::FontId::proportional(BAND_MODE_TEXT), Color32::WHITE)
            .size()
            .x
            + 2.0 * (ui.spacing().button_padding.x + 2.0);

        let fixed = 16.0 + tag_w + 6.0; // box margins + the VFO tag
        let avail = ui.available_width();
        // Try to keep the chip; give it up only when keeping it would push the
        // digits below the size at which they stop reading as a dial.
        let with_chip = fit.fit(avail - fixed - 8.0 - bm_w).min(PHONE_DIGIT_MAX);
        let band_mode = with_chip >= MIN_DIGIT;
        let size = if band_mode {
            with_chip
        } else {
            fit.fit(avail - fixed).clamp(MIN_DIGIT, PHONE_DIGIT_MAX)
        };

        let box_w = fixed + fit.width(size) + if band_mode { 8.0 + bm_w } else { 0.0 };
        crate::chrome::module_bare_h(ui, box_w, PHONE_FREQ_H, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0; // control every gap explicitly
            let (shown, ink, offset) = self.readout();
            ui.label(
                RichText::new(tag)
                    .size(13.0)
                    .strong()
                    .color(ink.unwrap_or_else(crate::theme::CYAN)),
            );
            ui.add_space(6.0);
            let new_hz = freq_display::show_typed(
                ui,
                crate::layout::salted_id(ui.ctx(), "main-freq"),
                shown,
                size,
                ink,
                self.readout_digits(),
            );
            if let Some(hz) = new_hz {
                cmds.push(Command::SetVfo { vfo: active, hz: hz - offset });
            }
            if band_mode {
                ui.add_space(8.0);
                self.band_mode_button(ui, cmds);
            }
        });
        band_mode
    }

    /// What the big frequency readout shows: the number, the ink to draw it in,
    /// and how far it sits from the dial.
    ///
    /// Normally that is the dial itself, in the resting amber, at no offset.
    /// While the transmitter is keyed and a repeater shift has put it somewhere
    /// else, the readout follows it there in the alert red — because on a
    /// repeater the number on the front of the radio is no longer the frequency
    /// being listened to, and a display that quietly went on showing the output
    /// while the transmitter was on the input would be saying something untrue
    /// at the one moment it matters. It is also what every radio with a duplex
    /// button does.
    ///
    /// The offset comes back with it so the readout stays *tunable*: a wheel
    /// turn or a typed frequency on those digits still has to move the VFO by
    /// what the operator changed, not jump it by the shift.
    ///
    /// The whole gap to the transmit frequency is used, not just the repeater's
    /// share of it, so a shift stacked on split or XIT reads as the frequency
    /// that is actually going out. What it is gated on is the repeater shift
    /// alone: split has always left this readout on the dial, and this is not
    /// the place to change that.
    fn readout(&self) -> (f64, Option<Color32>, f64) {
        readout_for(&self.state, self.tab_tx_on(), self.ui_settings.cw_qrg, self.cw_pitch_hz())
    }

    /// The band/mode chip's label, e.g. `20m · USB`.
    fn band_mode_label(&self) -> String {
        let rx = &self.state.rx[0];
        let mode =
            if sam_mrc_on(rx) { tr!("topbar-sam-mrc-chip") } else { rx.mode.label().to_string() };
        format!("{} · {}", self.state.band.label(), mode)
    }

    /// The name of the stored memory channel the active VFO is parked on, if
    /// any: same frequency to the Hz the readout shows, and same mode.
    fn memory_name_at_vfo(&self) -> Option<&str> {
        let hz = self.state.active_freq_hz().round() as i64;
        let mode = self.state.rx[0].mode;
        self.memories
            .iter()
            .find(|m| m.mode == mode && m.freq_hz.round() as i64 == hz)
            .map(|m| m.name.as_str())
    }

    /// The VFO that is *not* being tuned, as a MHz label.
    fn inactive_vfo_label(&self) -> String {
        let hz = match self.state.active_vfo {
            Vfo::A => self.state.vfo_b_hz,
            Vfo::B => self.state.vfo_a_hz,
        };
        format!("{hz:.6} MHz", hz = hz / 1e6)
    }

    /// The selected full scale for the calibrated HPSDR forward-power meter.
    /// Empty or invalid calibration deliberately leaves the backend's native
    /// TX meter unchanged.
    fn smeter_power_full_scale_w(&self) -> Option<f32> {
        let cfg = self.radio_cfg.as_ref()?;
        if cfg.backend != sdroxide_types::Backend::Hpsdr {
            return None;
        }
        let calibration = &cfg.hpsdr.power_meter;
        (calibration.is_configured() && calibration.validate().is_ok())
            .then_some(calibration.full_scale_w)
    }

    /// The S/N face's reading: the S/N guide's cells over the receive
    /// passband (dial + RIT + filter edges, the cursor on the panadapter):
    /// the mean over its width, the maximum at its middle. `None` while the guide has no
    /// mean — then the face is left out of the click cycle.
    // Why: HDZ 2026-11-09: "wenn wir S/N haben, da ein eigenes Instrument
    //      haben, die werden ja mit Linksklick durchgeschaltet".
    fn smeter_snr(&self) -> Option<smeter::SnrReading> {
        let g = self.snr_last.as_deref()?;
        let hz = self.state.rx_freq_hz();
        let lo = hz + f64::from(self.state.rx[0].filter_lo);
        let hi = hz + f64::from(self.state.rx[0].filter_hi);
        let (db, mid_db) = smeter::passband_snr(g.lo_hz, g.cell_hz, &g.snr_db, lo, hi)?;
        Some(smeter::SnrReading { db, mid_db, width_hz: hi - lo, frames: g.frames })
    }

    /// The trace face's speed step, direction and S range, as the
    /// right-click menu edits them.
    fn smeter_trace(&self) -> TraceSet {
        let u = &self.ui_settings;
        let (lo, hi) =
            crate::widgets::smeter::s_range_clamped(u.smeter_trace_lo, u.smeter_trace_hi);
        TraceSet { speed: u.smeter_trace_speed, newest_left: u.smeter_trace_newest_left, lo, hi }
    }

    /// Store the trace face's settings if they changed, in `[ui]` like the
    /// face itself.
    fn set_smeter_trace(&mut self, t: TraceSet) {
        if t != self.smeter_trace() {
            let u = &mut self.ui_settings;
            u.smeter_trace_speed = t.speed;
            u.smeter_trace_newest_left = t.newest_left;
            u.smeter_trace_lo = t.lo;
            u.smeter_trace_hi = t.hi;
            crate::app::persist::persist_ui_settings(&self.ui_settings);
        }
    }

    /// Take the face a click asked for and write it out.
    ///
    /// Straight to disk rather than left for eframe's periodic save: the face
    /// is a screen preference in `[ui]` (issue #185), it is written the moment
    /// it changes like every other one, and a session that ends in a `pkill`
    /// or a crash then still comes back on the instrument the operator chose.
    fn set_smeter_style(&mut self, style: sdroxide_types::SmeterStyle) {
        if self.ui_settings.smeter_style != style {
            self.ui_settings.smeter_style = style;
            crate::app::persist::persist_ui_settings(&self.ui_settings);
        }
    }

    /// The S-meter in a label-less box, always pinned top-right. Clicking it
    /// cycles the needle / bar / trace faces.
    ///
    /// The meter lays itself out against the rect it is given, so a shorter box
    /// is simply a smaller instrument and any width at all is a meter — which
    /// is what makes it the strip's width absorber. `compact` is the phone's
    /// 40 pt box: no room for an arc, so the needle is skipped, both in what is
    /// drawn and in what a click cycles to. The operator's persisted choice is
    /// left alone — the desktop it was made on still honours it. What width
    /// the phone's box gets is [`plan_phone_tail`]'s decision; the desktop
    /// packer makes its own.
    ///
    /// The bar and trace faces scale with the box, and the needle face keeps
    /// its scale readable by capping and centring it (see
    /// [`crate::widgets::smeter::NEEDLE_FACE_MAX_W`]).
    fn smeter_box(&mut self, ui: &mut egui::Ui, w: f32, h: f32, compact: bool) {
        let style = self.ui_settings.smeter_style;
        let shown = if compact { style.compact() } else { style };
        let mut picked = None;
        let mut trace = self.smeter_trace();
        let snr = self.smeter_snr();
        crate::chrome::module_bare_flush_h(ui, w, h, |ui| {
            let hover = tr!(
                "topbar-smeter-hover",
                reading = smeter::hover_text(self.meters.as_ref()),
                faces =
                    if compact { tr!("topbar-bar-trace") } else { tr!("topbar-needle-bar-trace") }
            );
            let resp = smeter::show(
                ui,
                self.meters.as_ref(),
                shown,
                smeter::TraceOpts::of(&self.ui_settings),
                snr.as_ref(),
                self.smeter_power_full_scale_w(),
            )
            .on_hover_text(smeter_hover(hover, shown));
            if resp.clicked() {
                let with = snr.is_some();
                picked = Some(if compact {
                    style.next_compact_with(with)
                } else {
                    style.next_with(with)
                });
            }
            if shown == sdroxide_types::SmeterStyle::Trace {
                smeter_trace_menu(&resp, &mut trace);
            }
        });
        if let Some(style) = picked {
            self.set_smeter_style(style);
        }
        self.set_smeter_trace(trace);
    }

    /// Combined VFO + RIT/XIT box: the VFO A/B utility chips on top, with the
    /// RIT/XIT tuning-offset controls stacked underneath. Bare and tall — this
    /// replaces the separate VFO and RIT/XIT boxes. Width past
    /// [`Self::vfo_rows_w`] is spent by the controls themselves: the utility
    /// chips widen, and the offset fields grow.
    fn vfo_rit_module(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, w: f32) {
        let tx_capable = self.tx_chrome_ok();
        let inner = w - 2.0 * crate::chrome::MODULE_MARGIN_X - 4.0;
        let chips = vfo_chip_labels(tx_capable, self.clip_peers);
        let extra1 = ((inner - chip_row_w(ui, &chips)) / chips.len() as f32).max(0.0);
        let fields = if tx_capable { 2.0 } else { 1.0 };
        let extra2 = ((inner - vfo_offsets_w(ui, tx_capable)) / fields).max(0.0);
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                ui.horizontal(|ui| self.vfo_util_chips(ui, cmds, extra1));
                ui.horizontal(|ui| self.vfo_offset_row(ui, cmds, false, extra2));
            });
        });
    }

    /// The VFO utility chips — the top row of the VFO/RIT box, and the head of
    /// the VFO menu. `extra` stretches each chip; the popup passes 0.
    fn vfo_util_chips(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, extra: f32) {
        let [swap, copy, split, sub] = VFO_CHIPS;
        if chip_stretched(ui, false, swap, extra).on_hover_text(tr!("topbar-swap-vfos")).clicked() {
            cmds.push(Command::SwapVfos);
        }
        if chip_stretched(ui, false, copy, extra).on_hover_text(tr!("topbar-copy-b")).clicked() {
            cmds.push(Command::CopyAtoB);
        }
        if self.clip_peers {
            let full = self.clip.is_some();
            let hint = match self.clip {
                None => tr!("topbar-clip"),
                Some(c) => tr!("topbar-clip-full", freq = clip_mhz(c.hz), mode = c.mode.label()),
            };
            let r = chip_stretched(ui, full, CLIP_CHIP, extra).on_hover_text(hint);
            let act = clip_click(full, r.clicked(), r.secondary_clicked())
                .map(|k| k.into_act(|| self.clip_load()));
            if let Some(act) = act {
                self.radio_tab_requests.push(super::RadioTabRequest::Clip(act));
            }
        }
        if chip_stretched(ui, self.state.split, split, extra).clicked() {
            cmds.push(Command::SetSplit(!self.state.split));
        }
        if chip_stretched(ui, self.state.sub_rx_enabled, sub, extra)
            .on_hover_text(tr!("topbar-second-receiver-right-ear-tunes"))
            .clicked()
        {
            cmds.push(Command::SetSubRx(!self.state.sub_rx_enabled));
        }
        if self.tx_chrome_ok() {
            self.duplex_chip(ui, cmds, extra);
        }
        self.repeater_tone_chip(ui, cmds, extra);
    }

    /// The RIT/XIT tuning offsets — the bottom row of the VFO/RIT box, and the
    /// tail of the VFO menu. `extra` widens each Hz field; the popup passes 0.
    fn vfo_offset_row(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        narrow: bool,
        extra: f32,
    ) {
        let tx_capable = self.tx_chrome_ok();
        // Wide enough for a signed 4-digit offset plus " Hz", and tall enough
        // to hit with a finger where the layout expects one.
        let hz_field = if narrow {
            egui::vec2(96.0, ui.spacing().interact_size.y.max(22.0))
        } else {
            egui::vec2(HZ_FIELD_W + extra, 22.0)
        };
        let rit = self.state.rit;
        if crate::chrome::chip(ui, rit.enabled, "RIT").clicked() {
            cmds.push(Command::SetRit { enabled: !rit.enabled, hz: rit.hz });
        }
        let mut rit_hz = rit.hz;
        if ui
            .add_sized(
                hz_field,
                DragValue::new(&mut rit_hz).speed(5).range(-9999..=9999).suffix(" Hz"),
            )
            .changed()
        {
            cmds.push(Command::SetRit { enabled: rit.enabled, hz: rit_hz });
        }
        if tx_capable {
            let xit = self.state.xit;
            if crate::chrome::chip(ui, xit.enabled, "XIT").clicked() {
                cmds.push(Command::SetXit { enabled: !xit.enabled, hz: xit.hz });
            }
            let mut xit_hz = xit.hz;
            if ui
                .add_sized(
                    hz_field,
                    DragValue::new(&mut xit_hz).speed(5).range(-9999..=9999).suffix(" Hz"),
                )
                .changed()
            {
                cmds.push(Command::SetXit { enabled: xit.enabled, hz: xit_hz });
            }
        }
    }

    /// The DUPLEX chip and the repeater-shift popup behind it.
    ///
    /// Lit — and in the warning colour, like the tone squelch — whenever the
    /// transmitter is not where the receiver is. That is the whole of the
    /// "split indicator" a repeater needs at a glance: the panadapter already
    /// draws the transmit marker at its real frequency, and the hover text
    /// spells the figure out.
    fn duplex_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, extra: f32) {
        let r = self.state.repeater;
        let shifted = r.shift != Shift::Simplex;
        let hover = if shifted {
            tr!(
                "topbar-repeater-shift-hover",
                shift = r.shift_label(),
                rx = format!("{:.6}", self.state.rx_freq_hz() / 1e6),
                tx = format!("{:.6}", self.state.tx_freq_hz() / 1e6),
                auto = if r.auto { tr!("topbar-band-plan") } else { String::new() }
            )
        } else if r.auto {
            tr!("topbar-repeater-shift-following-band-plan").to_string()
        } else {
            tr!("topbar-repeater-shift-transmit-above-below").to_string()
        };
        let btn = if shifted {
            accent_chip_stretched(
                ui,
                true,
                DUPLEX_CHIP,
                crate::theme::YELLOW(),
                crate::theme::INK_ON_BRIGHT(),
                extra,
            )
        } else {
            chip_stretched(ui, false, DUPLEX_CHIP, extra)
        }
        .on_hover_text(hover);

        let popup_id = egui::Popup::default_response_id(&btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.duplex_popup_since);
        let resp = egui::Popup::from_toggle_button_response(&btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                self.duplex_controls(ui, cmds);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.duplex_popup_since = Some(now);
            }
        }
    }

    /// The repeater shift: which way, how far, and what that works out to.
    fn duplex_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mut r = self.state.repeater;
        let mut changed = false;
        crate::chrome::menu_caption(ui, &tr!("topbar-repeater-shift"));
        ui.horizontal_wrapped(|ui| {
            for s in Shift::ALL {
                if crate::chrome::chip(ui, r.shift == s, s.tr()).clicked() {
                    r.shift = s;
                    // Chosen by hand, so stop following the plan — otherwise
                    // the next turn of the dial would put it straight back and
                    // the chip would look broken.
                    r.auto = false;
                    changed = true;
                }
            }
            if crate::chrome::chip(ui, r.auto, tr!("topbar-auto"))
                .on_hover_text(tr!("topbar-take-shift-band-plan-dial"))
                .clicked()
            {
                r.auto = !r.auto;
                changed = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("topbar-offset")).weak());
            let mut khz = f64::from(r.offset_hz) / 1e3;
            if crate::chrome::field(
                ui,
                DragValue::new(&mut khz)
                    .speed(5.0)
                    .range(0.0..=f64::from(MAX_OFFSET_HZ) / 1e3)
                    // Four decimals is a shift to the Hz. Nothing published
                    // needs them, but a hand-built machine might.
                    .max_decimals(4)
                    .suffix(" kHz"),
            )
            .changed()
            {
                r.offset_hz = (khz * 1e3).round().clamp(0.0, f64::from(MAX_OFFSET_HZ)) as u32;
                r.auto = false;
                changed = true;
            }
        });
        // What it works out to, on the settings as they stand in this popup —
        // the state's own figure is still the old one until the engine answers.
        let tx = self.state.tx_freq_hz() - self.state.repeater.shift_hz() + r.shift_hz();
        ui.label(
            RichText::new(format!(
                "RX {:.6}   TX {:.6} MHz",
                self.state.rx_freq_hz() / 1e6,
                tx / 1e6,
            ))
            .monospace()
            .size(11.0)
            .color(if r.shift == Shift::Simplex {
                crate::theme::gray(140)
            } else {
                crate::theme::YELLOW()
            }),
        );
        if changed {
            self.state.repeater = r; // optimistic echo
            cmds.push(Command::SetRepeater(r));
        }
    }

    /// The TONE chip in the VFO box, and the repeater signalling behind it: the
    /// CTCSS tone or DCS code that goes out under the voice, the 1750 Hz burst,
    /// and the receive tone squelch.
    ///
    /// Not the same control as the RX box's tone chip, which is a *readout* of
    /// what is arriving and only appears in NFM. This one is what the station
    /// sends, which is a thing to set up before there is anything to hear —
    /// and it carries the squelch as well, because a repeater directory gives
    /// the tone once and radios ask for it on both sides.
    fn repeater_tone_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, extra: f32) {
        let r = self.state.repeater;
        let sending = r.tx_tone();
        let hover = match (sending, r.burst_auto) {
            (Some(t), true) => tr!("topbar-tone-and-burst", tone = t.label(), ms = r.burst_ms),
            (Some(t), false) => tr!("topbar-tone-under-voice", tone = t.label()),
            (None, true) => {
                tr!("topbar-burst-every-over", ms = r.burst_ms)
            }
            (None, false) => tr!("topbar-repeater-tone-ctcss-dcs-goes").to_string(),
        };
        let lit = sending.is_some() || r.burst_auto;
        let btn = if lit {
            accent_chip_stretched(
                ui,
                true,
                TONE_CHIP,
                crate::theme::YELLOW(),
                crate::theme::INK_ON_BRIGHT(),
                extra,
            )
        } else {
            chip_stretched(ui, false, TONE_CHIP, extra)
        }
        .on_hover_text(hover);

        let popup_id = egui::Popup::default_response_id(&btn);
        let now = ui.input(|i| i.time);
        let alpha = crate::chrome::popup_fade_alpha(
            ui.ctx(),
            popup_id,
            now,
            &mut self.rpt_tone_popup_since,
        );
        let resp = egui::Popup::from_toggle_button_response(&btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                self.repeater_tone_controls(ui, cmds);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.rpt_tone_popup_since = Some(now);
            }
        }
    }

    /// The body of the TONE popup.
    fn repeater_tone_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mut r = self.state.repeater;
        let mut changed = false;
        let fm = self.state.rx[0].mode == Mode::Nfm;

        crate::chrome::menu_caption(ui, &tr!("topbar-transmit-tone"));
        if !fm {
            // Said rather than greyed out: the settings are worth arranging
            // ahead of the mode, and a memory stores them whatever mode it is
            // in. What is not worth doing is leaving the operator to wonder
            // why nothing goes out.
            ui.label(RichText::new(tr!("topbar-set-here-sent-nfm-sub")).weak().size(10.0));
        }
        ui.horizontal(|ui| {
            for m in ToneMode::ALL {
                if crate::chrome::chip(ui, r.tone == m, m.tr()).clicked() {
                    r.tone = m;
                    changed = true;
                }
            }
        });
        match r.tone {
            ToneMode::Off => {}
            ToneMode::Ctcss => {
                egui::ScrollArea::vertical().max_height(200.0).id_salt("rpt-ctcss").show(
                    ui,
                    |ui| {
                        egui::Grid::new("rpt-ctcss-grid").spacing([3.0, 3.0]).show(ui, |ui| {
                            for (i, &tenths) in sdroxide_types::CTCSS_TONES.iter().enumerate() {
                                let label = format!("{}.{}", tenths / 10, tenths % 10);
                                if crate::chrome::chip(ui, r.ctcss_tenths == tenths, label)
                                    .clicked()
                                {
                                    r.ctcss_tenths = tenths;
                                    changed = true;
                                }
                                if i % 10 == 9 {
                                    ui.end_row();
                                }
                            }
                        });
                    },
                );
            }
            ToneMode::Dcs => {
                ui.horizontal(|ui| {
                    for (invert, label) in
                        [(false, tr!("topbar-normal")), (true, tr!("topbar-invert"))]
                    {
                        if crate::chrome::chip(ui, r.dcs_invert == invert, label).clicked() {
                            r.dcs_invert = invert;
                            changed = true;
                        }
                    }
                });
                ui.label(RichText::new(tr!("topbar-bit-order-dcs-encoded-here")).weak().size(10.0));
                egui::ScrollArea::vertical().max_height(200.0).id_salt("rpt-dcs").show(ui, |ui| {
                    egui::Grid::new("rpt-dcs-grid").spacing([3.0, 3.0]).show(ui, |ui| {
                        for (i, &code) in DCS_CODES.iter().enumerate() {
                            if crate::chrome::chip(ui, r.dcs_code == code, format!("{code:03}"))
                                .clicked()
                            {
                                r.dcs_code = code;
                                changed = true;
                            }
                            if i % 8 == 7 {
                                ui.end_row();
                            }
                        }
                    });
                });
            }
        }

        crate::chrome::menu_caption(ui, &tr!("topbar-t-1750-hz-burst"));
        ui.horizontal(|ui| {
            if crate::chrome::chip(ui, r.burst_auto, tr!("topbar-every-over"))
                .on_hover_text(tr!("topbar-open-burst-every-time-transmitter"))
                .clicked()
            {
                r.burst_auto = !r.burst_auto;
                changed = true;
            }
            let mut ms = r.burst_ms;
            if crate::chrome::field(
                ui,
                DragValue::new(&mut ms).speed(10).range(BURST_MS_RANGE).suffix(" ms"),
            )
            .changed()
            {
                r.burst_ms = ms;
                changed = true;
            }
            // The single button the whole feature is named after: on receive it
            // keys, sends the burst and unkeys again; mid-over it plays over
            // the microphone.
            if crate::chrome::chip_accent_enabled(
                ui,
                fm,
                false,
                &tr!("topbar-send"),
                None,
                crate::theme::GREEN(),
                crate::theme::INK_ON_BRIGHT(),
            )
            .on_hover_text(if fm {
                tr!("topbar-send-burst-now-keying-transmitter")
            } else {
                tr!("topbar-nfm-only-burst-fm-repeater")
            })
            .clicked()
            {
                cmds.push(Command::ToneBurst);
            }
        });

        crate::chrome::menu_caption(ui, &tr!("topbar-receive-tone-squelch"));
        let heard = self.meters.as_ref().and_then(|m| m.tone);
        let armed = self.state.rx[0].tone_sql;
        // The shortcut that saves reading the tone out of one grid and finding
        // it again in another: a repeater directory gives one tone and the
        // radio wants it on both sides.
        if let Some(t) = r.tx_tone() {
            let want = match t {
                sdroxide_types::TxSubTone::Ctcss(tenths) => SubTone::Ctcss(tenths),
                sdroxide_types::TxSubTone::Dcs { .. } => SubTone::Dcs,
            };
            if armed != Some(want)
                && crate::chrome::chip(ui, false, tr!("topbar-match-tx", tone = t.label()))
                    .on_hover_text(tr!("topbar-require-receive-what-station-transmits"))
                    .clicked()
            {
                self.state.rx[0].tone_sql = Some(want); // optimistic echo
                cmds.push(Command::SetToneSquelch { rx: RxId::Main, tone: Some(want) });
            }
        }
        self.tone_controls(ui, cmds, heard, armed);

        if changed {
            self.state.repeater = r; // optimistic echo
            cmds.push(Command::SetRepeater(r));
        }
    }

    /// The VFO utility chips and the RIT/XIT offsets — the body of the VFO
    /// menu. See [`crate::chrome::control_row`] for `narrow`.
    fn vfo_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, narrow: bool) {
        crate::chrome::control_row(ui, narrow, |ui| self.vfo_util_chips(ui, cmds, 0.0));
        crate::chrome::control_row(ui, narrow, |ui| self.vfo_offset_row(ui, cmds, narrow, 0.0));
    }

    /// The VFO/RIT box's natural width: the wider of the utility-chip row and
    /// the RIT/XIT row, plus the box margins and a little rounding slack. A
    /// receive-only rig has no XIT, and stops paying for it.
    fn vfo_rows_w(&self, ui: &egui::Ui) -> f32 {
        let tx_capable = self.tx_chrome_ok();
        chip_row_w(ui, &vfo_chip_labels(tx_capable, self.clip_peers))
            .max(vfo_offsets_w(ui, tx_capable))
            + 2.0 * crate::chrome::MODULE_MARGIN_X
            + 4.0
    }

    /// The band/mode selector button plus the floating popup with the band +
    /// mode + digital button rows.
    fn band_mode_button(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        self.band_mode_chip(ui, cmds, 0.0);
    }

    /// [`Self::band_mode_button`], `extra` points wider than its label — its
    /// share of what the S-meter beside it could not take of the phone's row.
    fn band_mode_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, extra: f32) {
        let mode = self.state.rx[0].mode;
        let label = RichText::new(self.band_mode_label()).size(BAND_MODE_TEXT);
        let w = crate::chrome::chip_width(ui, &self.band_mode_label(), Some(BAND_MODE_TEXT))
            + extra.max(0.0);
        let size = egui::vec2(w, band_mode_h(ui));
        let btn = crate::chrome::chip_lit_sized(
            ui,
            label,
            crate::theme::GREEN(),
            crate::theme::INK_ON_BRIGHT(),
            size,
        );

        let can_dock = self.band_dock_room.is_some();
        if self.band_docked && can_dock {
            if btn
                .on_hover_text(if self.band_dock_visible {
                    tr!("topbar-hide-docked-band-selector-click")
                } else {
                    tr!("topbar-show-docked-band-selector")
                })
                .clicked()
            {
                self.band_dock_visible = !self.band_dock_visible;
                self.remember_band_dock();
            }
            return;
        }

        // The same scrolled, viewport-sized popup the menu chips use. This is
        // the longest menu in the program — three sections and forty chips —
        // and it opens on every layout, so it is the one that has to be held
        // inside the screen in both directions rather than hang off it.
        let (state, caps) = (&self.state, &self.caps);
        let stated = self.radio_cfg.as_ref().is_some_and(|c| !c.freq_ranges_rx.is_empty());
        let (conditions, daylight) = (self.band_conditions.as_ref(), self.daylight);
        let station_tx = self.marks_tx_modes();
        let recent = &self.workplaces;
        let here = (Band::containing(state.active_freq_hz()), mode);
        let popup_id = egui::Popup::default_response_id(&btn);
        let mut dock = false;
        let mut probes = self.probe_row();
        put_all_modes(ui.ctx(), self.view.all_modes);
        crate::chrome::fading_menu_popup(ui, &btn, &mut self.mode_popup_since, |ui| {
            if can_dock
                && crate::chrome::chip(ui, false, tr!("topbar-dock"))
                    .on_hover_text(tr!("topbar-keep-band-mode-selector-open"))
                    .clicked()
            {
                dock = true;
            }
            ui.add_space(2.0);
            crate::app::workplaces::workplace_rows(ui, recent, here, state.active_vfo, cmds);
            band_mode_menu(
                ui,
                mode,
                state,
                caps.as_ref(),
                stated,
                conditions,
                daylight,
                station_tx,
                &mut probes,
                cmds,
            );
        });
        self.view.all_modes = all_modes(ui.ctx());
        if let Some(p) = probes.picked {
            self.open_probe(p);
            egui::Popup::close_id(ui.ctx(), popup_id);
        }
        if dock {
            self.band_docked = true;
            self.band_dock_visible = true;
            self.remember_band_dock();
            egui::Popup::close_id(ui.ctx(), popup_id);
        }
    }

    /// The band/mode selector's body — the same [`band_mode_menu`] the popup
    /// draws, for the docked column and the selector's own window alike, so
    /// the two cannot come apart.
    pub(in crate::app) fn band_menu_body(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mode = self.state.rx[0].mode;
        let stated = self.radio_cfg.as_ref().is_some_and(|c| !c.freq_ranges_rx.is_empty());
        let here = (Band::containing(self.state.active_freq_hz()), mode);
        crate::app::workplaces::workplace_rows(
            ui,
            &self.workplaces,
            here,
            self.state.active_vfo,
            cmds,
        );
        let mut probes = self.probe_row();
        put_all_modes(ui.ctx(), self.view.all_modes);
        band_mode_menu(
            ui,
            mode,
            &self.state,
            self.caps.as_ref(),
            stated,
            self.band_conditions.as_ref(),
            self.daylight,
            self.marks_tx_modes(),
            &mut probes,
            cmds,
        );
        self.view.all_modes = all_modes(ui.ctx());
        if let Some(p) = probes.picked {
            self.open_probe(p);
        }
    }

    /// Which PROBES chips in the band/mode menu are lit: the window is open,
    /// or its decoder is running with the window closed — the same rule the
    /// SAT and ISM chips in the system row follow.
    fn probe_row(&self) -> ProbeRow {
        let qo100_page = self.show_sat && self.sat_tab == crate::app::sat::SatTab::Qo100;
        let lit = Probe::ALL
            .into_iter()
            .filter(|p| match p {
                Probe::Ism => self.show_ism || self.state.ism.any_enabled(),
                Probe::Sondes => self.sonde.show || self.state.sonde.enabled,
                Probe::Sat => (self.show_sat && !qo100_page) || self.sat_track.is_some(),
                Probe::WxSat => self.wxsat.show || self.state.wxsat.enabled,
                Probe::Qo100 => qo100_page || self.state.qo100.enabled,
            })
            .collect();
        ProbeRow { lit, picked: None }
    }

    /// A PROBES chip was clicked: open its window, or close it if it is
    /// already the one showing. QO-100 and SAT share the SATELLITE window and
    /// differ by its page, so each one opens the window on its own page.
    pub(in crate::app) fn open_probe(&mut self, p: Probe) {
        use crate::app::sat::SatTab;
        match p {
            Probe::Ism => self.show_ism = !self.show_ism,
            Probe::Sondes => self.sonde.show = !self.sonde.show,
            Probe::WxSat => self.wxsat.show = !self.wxsat.show,
            Probe::Sat => {
                if self.show_sat && self.sat_tab != SatTab::Qo100 {
                    self.show_sat = false;
                } else {
                    self.show_sat = true;
                    self.sat_tab = SatTab::Satellites;
                }
            }
            Probe::Qo100 => {
                if self.show_sat && self.sat_tab == SatTab::Qo100 {
                    self.show_sat = false;
                } else {
                    self.show_sat = true;
                    self.sat_tab = SatTab::Qo100;
                }
            }
        }
    }

    /// The band/mode selector docked as a column beside the panadapter: the
    /// same [`band_mode_menu`] the popup draws, with its own window and close.
    pub(in crate::app) fn band_dock_panel(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        // No room this frame — a phone, or a window too narrow to spare the
        // waterfall its share. Hidden rather than undocked: the band chip
        // opens the popup meanwhile, and widening the window brings the column
        // back where it was.
        let Some(max_w) = self.band_dock_room else { return };
        egui::Panel::right(crate::layout::salted_id(ui.ctx(), "band-dock"))
            .resizable(true)
            .default_size((ui.available_width() * 0.4).clamp(BAND_DOCK_MIN_W, 280.0))
            // Re-applied every frame, so a column dragged wide on a big window
            // gives the width back when the window narrows.
            .size_range(BAND_DOCK_MIN_W..=max_w)
            .frame(
                egui::Frame::new()
                    .fill(crate::theme::PANEL())
                    .inner_margin(egui::Margin::symmetric(9, 7)),
            )
            .show(ui, |ui| {
                // Two buttons: out to a window of its own, and close — back
                // into the band chip's popup, whose DOCK brings the column
                // back. The title takes what is left, cut short rather than
                // run under the buttons.
                // Why: HDZ 2026-12-02: "der angedockte Dialog braucht nicht so
                //      viele Schließfenster, die alle das gleiche machen, da
                //      reicht doch nur der Pfeil zum Popout und Schließen,
                //      außerdem Text überdeckt".
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if crate::chrome::chip(ui, false, "×")
                            .on_hover_text(tr!("topbar-close-band-dock"))
                            .clicked()
                        {
                            self.band_docked = false;
                        }
                        // Out to a window of its own, where it can be as wide
                        // as the operator likes without taking the waterfall's
                        // width (native only: a browser has one window).
                        #[cfg(not(target_arch = "wasm32"))]
                        if crate::chrome::chip_window_icon(ui, crate::chrome::WindowIcon::Out)
                            .on_hover_text(tr!("topbar-band-window2-hint"))
                            .clicked()
                        {
                            self.band_docked = false;
                            self.set_module_detached(
                                sdroxide_types::DetachableModule::BandMenu,
                                true,
                            );
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(tr!("topbar-band-mode"))
                                        .size(11.0)
                                        .strong()
                                        .color(crate::theme::CYAN()),
                                )
                                .truncate(),
                            );
                        });
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .id_salt("band-dock-scroll")
                    .show(ui, |ui| self.band_menu_body(ui, cmds));
            });
        // Closed or sent out to its window: remembered as undocked.
        if !self.band_docked {
            self.remember_band_dock();
        }
    }

    /// [`rx_rows`] against this radio: what the front end offers, what the
    /// AGC is set to, and what mode the receiver is in.
    fn rx_rows(&self, ui: &egui::Ui) -> RxRows {
        let stages = self.rx_gains().len();
        let rails: Vec<String> =
            self.bar_gains().iter().map(|g| gain_label(&g.name, stages)).collect();
        let mut front: Vec<&[&str]> = self.front_chips().iter().map(|c| c.labels).collect();
        // The ELAD SPAN chip rides the same row, priced at its widest label.
        if self.elad_bw_applies() {
            front.push(&["SPAN 6144k"]);
        }
        if self.sdrplay_if_applies() {
            front.push(&["SR 62.5k", "SR 10M"]);
            front.push(&[SDRPLAY_IF_ZERO_LABEL, SDRPLAY_IF_LOW_LABEL]);
        }
        rx_rows(
            ui,
            &rails,
            &front,
            self.decim_range().is_some(),
            self.state.rx[0].agc == AgcMode::Off,
            self.state.rx[0].mode,
            self.elad_monitor_chips(),
            self.heard_audio_is_the_rigs(),
        )
    }

    /// The Receiver + Filter/Noise box's natural width: the wider of its two
    /// rows once [`rx_rows`] has balanced them, plus the box margins and a
    /// little rounding slack. Which row leads changes with the rig and the
    /// state: the noise row usually, the receive row once it carries both a
    /// front-end gain rail and the manual-gain rail that appears with the AGC
    /// off.
    fn rx_filter_w(&self, ui: &egui::Ui) -> f32 {
        self.rx_rows(ui).w() + 2.0 * crate::chrome::MODULE_MARGIN_X + 4.0
    }

    /// Combined Receiver + Filter/Noise box: volume, gain and AGC on top, with
    /// the squelch + noise + mute/record chips stacked underneath. Bare and
    /// tall, like the VFO/RIT box. Width past [`Self::rx_filter_w`] goes to
    /// the Vol and SQL rails — one per row, so both rows grow by the same
    /// amount (the Gain and Man rails pin their own width and stay put).
    fn rx_filter_module(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, w: f32) {
        let extra = (w - self.rx_filter_w(ui)).clamp(0.0, LEVEL_STRETCH_MAX);
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                ui.spacing_mut().slider_width = LEVEL_RAIL_W + extra;
                self.rx_controls(ui, cmds, false);
            });
        });
    }

    /// The device's front-end RX gain, if it has one the software can set — the
    /// Hermes-Lite 2's LNA, a SoapySDR device's first RX stage. A rig with none
    /// (a CAT radio on a sound card) gets no slider and no extra module width,
    /// so nothing moves for the people who can't use it.
    fn rx_gains(&self) -> Vec<GainElement> {
        self.caps
            .as_ref()
            .map(|c| c.gains.iter().filter(|g| g.direction == Direction::Rx).cloned().collect())
            .unwrap_or_default()
    }

    /// The gain stages the receive row carries as rails: up to
    /// [`BAR_GAIN_STAGES`] of the front end's, attenuators first because
    /// that is the order the signal meets them in (an RX-888's ATT ahead of
    /// its VGA), the rest in the front end's own order. The front end's list
    /// itself is left alone — rigctld reads its first entry as the RF gain.
    // Why: HDZ 2026-11-09: "es fehlt ein AGC-Regler" → the bar showed only
    //      the first stage; "bringen wir drei unter?".
    fn bar_gains(&self) -> Vec<GainElement> {
        let mut g = self.rx_gains();
        // An RX-888 answers to different stages on its two inputs: ATT and
        // VGA act on HF and are held on VHF, the tuner gain acts on VHF and
        // does nothing on HF. The bar carries the set for the band the
        // receiver reports — see [`Rx888Panel`].
        // Why: HDZ 2026-11-09: "RF hat gar keine Möglichkeit was zu setzen
        //      für RX888, kann der weg?"
        //      HDZ 2026-11-15: „wenn der Modus umschaltet, dann muss ein
        //      anderer Regler ins Bedienpanel“
        if let Some(panel) = self.rx888_panel() {
            g.retain(|e| panel.carries(&e.name));
        }
        g.sort_by_key(|e| e.max_db > 0.0);
        g.truncate(BAR_GAIN_STAGES);
        g
    }

    /// The front end's switches the receive row carries as chips beside the
    /// gain rails: a HackRF's RF amplifier, an RX-888's VGA range.
    // Why: HDZ 2026-11-09: "rx gain als chip mit toggle und die drei Regler,
    //      mit Amp".
    fn front_chips(&self) -> Vec<FrontChip> {
        if let Some(panel) = self.rx888_panel() {
            return vec![panel.chip()];
        }
        match self.caps.as_ref().map(|c| c.driver.as_str()) {
            Some("hackrf") => vec![FrontChip::HACKRF_AMP],
            Some("pluto") => vec![FrontChip::PLUTO_AGC],
            _ => Vec::new(),
        }
    }

    /// Which of an RX-888's two control sets the receive row carries, from the
    /// band the receiver reports beside its gains; `None` on any other front
    /// end.
    fn rx888_panel(&self) -> Option<Rx888Panel> {
        self.caps
            .as_ref()
            .is_some_and(|c| c.driver == "rx888")
            .then(|| Rx888Panel::for_band(sdroxide_types::Rx888Config::on_vhf(&self.state.gains)))
    }

    /// Whether `element` is an RX-888 tuner setting, which the bar reads from
    /// and writes to the radio's config rather than the reported gains — see
    /// [`Self::rx888_tuner_value`].
    fn is_rx888_tuner(&self, element: &str) -> bool {
        use sdroxide_types::Rx888Config as R;
        self.rx888_panel().is_some()
            && (element == R::TUNER_GAIN_ELEMENT || element == R::TUNER_AGC_ELEMENT)
    }

    /// The RX-888 tuner's gain or AGC switch as Settings → Radio holds it.
    ///
    /// The tuner's two settings live in the radio's config, where the
    /// Settings page edits them, and the receiver does not report them back.
    /// The bar reads and writes the same fields, so both places show one
    /// number whichever of them moved it last.
    fn rx888_tuner_value(&mut self, element: &str) -> Option<f64> {
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
        let t = &self.radio_cfg.as_ref()?.rx888;
        Some(match element {
            sdroxide_types::Rx888Config::TUNER_AGC_ELEMENT => f64::from(u8::from(t.tuner_agc)),
            _ => t.tuner_gain_db,
        })
    }

    /// Set an RX-888 tuner setting the way Settings → Radio does: into the
    /// radio's config, which is saved, and to the receiver as `SetGain`.
    fn set_rx888_tuner(&mut self, cmds: &mut Vec<Command>, element: &str, db: f64) {
        if let Some(cfg) = self.radio_cfg.as_mut() {
            match element {
                sdroxide_types::Rx888Config::TUNER_AGC_ELEMENT => cfg.rx888.tuner_agc = db >= 0.5,
                _ => cfg.rx888.tuner_gain_db = db,
            }
            self.ctrl.set_radio_config(cfg.clone());
        }
        cmds.push(Command::SetGain { dir: Direction::Rx, element: element.into(), db });
    }

    /// Whether an RSP's automatic LNA is running, when `element` is the stage
    /// it drives; `None` for every other rail. Read from the gains the source
    /// publishes, where it reports the switch beside the LNA state.
    fn sdrplay_auto_lna(&self, element: &str) -> Option<bool> {
        use sdroxide_types::SdrPlayConfig as S;
        (element == S::LNA_ELEMENT && self.caps.as_ref().is_some_and(|c| c.driver == "sdrplay"))
            .then(|| self.state.gains.iter().any(|(n, v)| n == S::AUTO_LNA_ELEMENT && *v >= 0.5))
    }

    /// Switch an RSP's automatic LNA the way Settings → Radio does: into the
    /// radio's config, which is saved so it is still on after a restart, and
    /// to the receiver as `SetGain`.
    fn set_sdrplay_auto_lna(&mut self, cmds: &mut Vec<Command>, on: bool) {
        let element = sdroxide_types::SdrPlayConfig::AUTO_LNA_ELEMENT;
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
        if let Some(cfg) = self.radio_cfg.as_mut() {
            cfg.sdrplay.auto_lna = on;
            self.ctrl.set_radio_config(cfg.clone());
        }
        let db = f64::from(u8::from(on));
        // Optimistic echo, so the label lights on the click.
        match self.state.gains.iter_mut().find(|(n, _)| n == element) {
            Some((_, d)) => *d = db,
            None => self.state.gains.push((element.to_string(), db)),
        }
        cmds.push(Command::SetGain { dir: Direction::Rx, element: element.into(), db });
    }

    /// One [`FrontChip`]: lit while it is anything but its first setting
    /// (the amplifier on, a VGA range forced), a click steps it on.
    fn front_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, c: &FrontChip) {
        let tuner = self.is_rx888_tuner(c.element);
        let v = if tuner {
            self.rx888_tuner_value(c.element).unwrap_or(0.0)
        } else {
            self.state.gains.iter().find(|(n, _)| n == c.element).map_or(0.0, |(_, v)| *v)
        };
        let i = (v.round().max(0.0) as usize).min(c.labels.len() - 1);
        let hint = match c.element {
            sdroxide_types::Rx888Config::VGA_RANGE_ELEMENT => tr!("topbar-rx888-vga-range-hint"),
            sdroxide_types::Rx888Config::TUNER_AGC_ELEMENT => tr!("topbar-rx888-tuner-agc-hint"),
            sdroxide_types::PlutoConfig::AGC_ELEMENT => tr!("topbar-pluto-agc-hint"),
            _ => tr!("topbar-hackrf-amp-hint"),
        };
        if crate::chrome::chip(ui, i != 0, c.labels[i]).on_hover_text(hint).clicked() {
            let mut next = ((i + 1) % c.labels.len()) as f64;
            if c.element == sdroxide_types::PlutoConfig::AGC_ELEMENT {
                // Off → slow → fast → off; hybrid (3) is never stepped to.
                next = if i >= 2 { 0.0 } else { (i + 1) as f64 };
                self.set_pluto_agc_config(next);
            }
            if tuner {
                self.set_rx888_tuner(cmds, c.element, next);
                return;
            }
            match self.state.gains.iter_mut().find(|(n, _)| n == c.element) {
                Some((_, d)) => *d = next,
                None => self.state.gains.push((c.element.to_string(), next)),
            }
            cmds.push(Command::SetGain { dir: Direction::Rx, element: c.element.into(), db: next });
        }
    }

    /// Keep the radio's config in step with an AGC chosen on the bar, the way
    /// [`Self::set_sdrplay_auto_lna`] does for an RSP: Settings → Radio shows
    /// the same mode, and it is still in force after a reconnect.
    fn set_pluto_agc_config(&mut self, code: f64) {
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
        if let Some(cfg) = self.radio_cfg.as_mut() {
            cfg.pluto.agc = sdroxide_types::PlutoAgc::from_code(code);
            self.ctrl.set_radio_config(cfg.clone());
        }
    }

    /// Whether a hardware AGC owns `element`, so a rail on it would move
    /// nothing (Pluto) or quietly switch the AGC off (an RTL-SDR's tuner
    /// loops, which a manual gain write disables).
    fn hardware_agc_owns(&self, element: &str) -> bool {
        use sdroxide_types::{RtlSdrAgc, RtlSdrConfig as R};
        self.pluto_agc_owns_gain(element)
            || self.rx888_tuner_agc_owns(element)
            || (self.caps.as_ref().is_some_and(|c| c.driver == "rtlsdr")
                && [
                    R::TUNER_GAIN_ELEMENT,
                    R::LNA_GAIN_ELEMENT,
                    R::MIX_GAIN_ELEMENT,
                    R::IF_GAIN_ELEMENT,
                ]
                .contains(&element)
                && self.state.gains.iter().any(|(n, v)| {
                    n == R::AGC_ELEMENT && RtlSdrAgc::from_code(*v as u8).tuner_auto()
                }))
    }

    /// Whether `element` is an RX-888's tuner gain while the R828D runs its own
    /// LNA and mixer loops, which overwrite a manual gain. Read from the
    /// radio's config, like the rail itself ([`Self::rx888_tuner_value`]).
    fn rx888_tuner_agc_owns(&self, element: &str) -> bool {
        element == sdroxide_types::Rx888Config::TUNER_GAIN_ELEMENT
            && self.rx888_panel().is_some()
            && self.radio_cfg.as_ref().is_some_and(|r| r.rx888.tuner_agc)
    }

    /// Whether `element` is a PlutoSDR's receive gain while the AD9361's own
    /// AGC runs — when the part ignores the register, so a slider on it would
    /// move nothing. Read from the AGC mode the source publishes beside the
    /// gain.
    fn pluto_agc_owns_gain(&self, element: &str) -> bool {
        self.caps.as_ref().is_some_and(|c| c.driver == "pluto")
            && element == sdroxide_types::PlutoConfig::RF_GAIN_ELEMENT
            && self.state.gains.iter().any(|(n, v)| {
                n == sdroxide_types::PlutoConfig::AGC_ELEMENT
                    && sdroxide_types::PlutoAgc::from_code(*v) != sdroxide_types::PlutoAgc::Manual
            })
    }

    /// Whether the SQL rail drives the *radio's* squelch rather than the
    /// engine's own gate — true on a transceiver that hands us audio it has
    /// already squelched, which is the only front end where the software gate
    /// cannot reach what is muting the operator.
    fn rig_squelch(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.commands_squelch)
    }

    /// The device rate the front end is streaming, and the deepest decimation
    /// it has the bandwidth for. `None` on a radio with no IQ to decimate — a
    /// CAT rig on a sound card — and on one already streaming so narrow a span
    /// that halving it would leave a single channel.
    fn decim_range(&self) -> Option<(f64, u32)> {
        // The sound-card receiver decimates itself (/2, /4, /8 in Settings →
        // Radio), and the engine does not decimate it again.
        if self.caps.as_ref().is_some_and(|c| c.audio_mode || c.driver == "soundcard") {
            return None;
        }
        // The published rate is what the receiver runs at, which is already
        // divided by whatever decimation is in force; the device's own rate —
        // the one the ceiling is worked out from — is the two multiplied back
        // together.
        let device_hz = self.state.sample_rate * self.state.decimation.max(1) as f64;
        let max = sdroxide_types::max_decimation(device_hz);
        (max > 1).then_some((device_hz, max))
    }

    /// Front-end decimation: how much of the span to throw away before the
    /// receiver sees any of it.
    ///
    /// A cycling chip rather than a combo, for the reason set out beside the
    /// AGC chip in [`Self::rx_controls`]. It sits with the front-end gain
    /// rather than with the noise chips because it is the same kind of control
    /// — what the receiver is given to work with, decided once for the whole
    /// radio, rather than something done to one receiver's audio afterwards.
    fn decim_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let Some((device_hz, max)) = self.decim_range() else { return };
        let now = self.state.decimation.max(1);
        let label = if now > 1 { format!("DEC /{now}") } else { tr!("topbar-dec-off").to_string() };
        let span_hz = device_hz / now as f64;
        let span = if span_hz >= 1e6 {
            format!("{:.3} MHz", span_hz / 1e6)
        } else {
            format!("{:.0} kHz", span_hz / 1e3)
        };
        let what = if now > 1 {
            tr!(
                "topbar-decimation-on",
                n = now,
                msps = format!("{:.3}", device_hz / 1e6),
                span = span.to_string()
            )
        } else {
            tr!("topbar-decimation-off", span = span.to_string())
        };
        let hint = tr!("topbar-decimation-hint", what = what.to_string(), max = max);
        if crate::chrome::chip(ui, now > 1, label).on_hover_text(hint).clicked() {
            let next = if now * 2 > max { 1 } else { now * 2 };
            cmds.push(Command::SetDecimation(next));
            // Ours: the view keeps its zoom when this one lands.
            self.decim_asks.push(next, ui.ctx().input(|i| i.time));
        }
    }

    /// Whether the radio is an ELAD, whose stream rate — the width of the
    /// whole panadapter — has a chip of its own beside DEC.
    fn elad_bw_applies(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.driver == "elad")
    }

    /// The ELAD's bandwidth: which of its six stream rates sdroxide reads it at.
    ///
    /// The same setting as Settings → Radio → Sample rate, put where it can be
    /// reached without opening Settings, because on an FDM-DUO it has to
    /// follow whatever mode the radio was last left in (by ELAD's own software,
    /// for one). Cycling, like DEC beside it and for the same reason: a combo
    /// inside the RX menu closes the menu. Click goes one rate wider,
    /// right-click one narrower; either saves the setting and reopens the
    /// radio, which is what Apply in Settings does for it.
    fn elad_bw_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        use sdroxide_types::ELAD_SAMPLE_RATES;
        if !self.elad_bw_applies() {
            return;
        }
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
        let Some(now) = self.radio_cfg.as_ref().map(|r| r.elad.sample_rate_hz) else { return };
        let label = format!("SPAN {}k", now / 1000);
        let hint = tr!("topbar-elad-bw-hint", khz = (now / 1000).to_string());
        let resp = crate::chrome::chip(ui, false, label).on_hover_text(hint);
        let at = ELAD_SAMPLE_RATES.iter().position(|&r| r == now);
        let n = ELAD_SAMPLE_RATES.len();
        let next = if resp.clicked() {
            Some(ELAD_SAMPLE_RATES[at.map_or(0, |i| (i + 1) % n)])
        } else if resp.secondary_clicked() {
            Some(ELAD_SAMPLE_RATES[at.map_or(0, |i| (i + n - 1) % n)])
        } else {
            None
        };
        if let Some(rate) = next
            && rate != now
            && let Some(cfg) = self.radio_cfg.as_mut()
        {
            cfg.elad.sample_rate_hz = rate;
            cmds.push(Command::SetRadioConfig { cfg: Box::new(cfg.clone()), reopen: true });
        }
    }

    /// Whether the radio is an SDRplay RSP, whose single tuner can run at zero
    /// IF or at a low IF ([`sdroxide_types::SdrPlayConfig::low_if`]).
    fn sdrplay_if_applies(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.driver == "sdrplay")
    }

    /// IF 1.62M / IF 0: the RSP's intermediate frequency, as a switch. Lit
    /// while the tuner runs at the 1.620 MHz low IF (the LO beside the band,
    /// no DC spike, leakage or image mid-span), dark at an IF of 0 — direct
    /// conversion. The label carries the value, so the dark state reads as
    /// "no IF", the way `DEC off` and `AGC OFF` read beside it.
    ///
    /// A click switches, saves and reopens the radio, as Apply in Settings
    /// does: the service takes a new IF only at the start of a session. From a
    /// rate wider than the low IF reaches, the click goes to 2 Msps and
    /// remembers the wide rate; the click back to IF 0 restores it. Greyed,
    /// lit, while an RSPduo runs both tuners, which are at the low IF anyway.
    // Why: HDZ 2026-11-13: "im Panel wäre noch Platz für einen Chip zeroIF".
    // Why: HDZ 2026-11-29: ZERO IF on a dark chip read as "zero IF off" — "das
    //      finde ich nicht gui konsistent"; and LOW IF names no antipode of
    //      zero ("low impliziert low high"). The API's own axis is the IF in
    //      kHz (`IF_ZERO`, `IF_1_620`), so the chip names that value.
    //      Rejected: cycling 0 → 450k → 1.62M → 2.048M — each IF is pinned to
    //      an ADC clock and filter, so the steps would retune the span behind
    //      the operator's back (that is the SR chip's job).
    // Why: HDZ 2026-11-29: "mit dem umschalten der zf geht er immer auf 2ms
    //      zurück und dann ist das breitbandige zurückschalten etwas nervig".
    fn sdrplay_if_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        use sdroxide_types::SdrPlayConfig;
        if !self.sdrplay_if_applies() {
            return;
        }
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
        let Some(sp) = self.radio_cfg.as_ref().map(|r| r.sdrplay.clone()) else { return };
        let dual = sp.wants_dual_tuner();
        let low = dual || sp.runs_low_if();
        let label = if low { SDRPLAY_IF_LOW_LABEL } else { SDRPLAY_IF_ZERO_LABEL };
        let resp = ui
            .add_enabled_ui(!dual, |ui| crate::chrome::chip(ui, low, label))
            .inner
            .on_hover_text(if low {
                tr!("topbar-sdrplay-if-on-hint")
            } else {
                tr!("topbar-sdrplay-if-off-hint")
            })
            .on_disabled_hover_text(tr!("topbar-sdrplay-if-dual"));
        if resp.clicked()
            && let Some(cfg) = self.radio_cfg.as_mut()
        {
            let sp = &mut cfg.sdrplay;
            if low {
                match self.sdrplay_wide_rate_hz.take() {
                    // Back to the span left behind: past 2 Msps the tuner can
                    // only run at IF 0, so the low-IF wish may stay as it is
                    // and comes back by itself on a rate it reaches.
                    Some(wide) if wide > SdrPlayConfig::LOW_IF_MAX_HZ => sp.sample_rate_hz = wide,
                    _ => sp.low_if = false,
                }
            } else {
                if sp.sample_rate_hz > SdrPlayConfig::LOW_IF_MAX_HZ {
                    self.sdrplay_wide_rate_hz = Some(sp.sample_rate_hz);
                }
                sp.low_if = true;
                sp.sample_rate_hz = sp.sample_rate_hz.min(SdrPlayConfig::LOW_IF_MAX_HZ);
                if sp.bw_khz > SdrPlayConfig::DUAL_MAX_BW_KHZ {
                    sp.bw_khz = 0;
                }
            }
            cmds.push(Command::SetRadioConfig { cfg: Box::new(cfg.clone()), reopen: true });
        }
    }

    /// SR: the RSP's sample rate — the span of the whole panadapter — on the
    /// panel, as SDRuno keeps SR beside IF MODE on its main panel. Click for
    /// the next wider rate, right-click for the next narrower; either saves it
    /// and reopens the radio, like Sample rate in Settings → Radio. The ladder
    /// is the one Settings offers: the single-tuner one, or the short one an
    /// RSPduo has with both tuners running. Past 2 Msps the tuner runs at IF 0
    /// and the IF chip goes dark by itself; back at 2 Msps or below, the low
    /// IF returns if it was asked for. A filter set wider than the new rate
    /// goes back to auto rather than alias.
    ///
    /// Unlit, like the ELAD's SPAN chip: a rate is a value, not a switch.
    // Why: HDZ 2026-11-29: "wäre die auflösung im bedienpanel eigentlich nicht
    //      eine wünschenswerte zusätzliche option … wie war das eigentlich bei
    //      sdr uno gelöst"; "ja mach, dann ist es wenigstens bequem von vorne
    //      zu bedienen".
    fn sdrplay_rate_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        use sdroxide_types::SdrPlayConfig;
        if !self.sdrplay_if_applies() {
            return;
        }
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
        let Some(sp) = self.radio_cfg.as_ref().map(|r| r.sdrplay.clone()) else { return };
        let rates: &[f64] = if sp.wants_dual_tuner() {
            &SdrPlayConfig::DUAL_SAMPLE_RATES
        } else {
            &SdrPlayConfig::SAMPLE_RATES
        };
        let now = sp.sample_rate_hz;
        let resp = crate::chrome::chip(ui, false, sdrplay_rate_label(now))
            .on_hover_text(tr!("topbar-sdrplay-rate-hint"));
        let at = rates.iter().position(|&r| (r - now).abs() < 1.0);
        let n = rates.len();
        // A rate off the ladder (set elsewhere) steps to the nearest rung in
        // the direction asked, not to the ladder's start.
        let next = if resp.clicked() {
            Some(
                rates[at.map_or_else(
                    || rates.iter().position(|&r| r > now + 1.0).unwrap_or(0),
                    |i| (i + 1) % n,
                )],
            )
        } else if resp.secondary_clicked() {
            Some(
                rates[at.map_or_else(
                    || rates.iter().rposition(|&r| r < now - 1.0).unwrap_or(n - 1),
                    |i| (i + n - 1) % n,
                )],
            )
        } else {
            None
        };
        if let Some(rate) = next
            && (rate - now).abs() >= 1.0
            && let Some(cfg) = self.radio_cfg.as_mut()
        {
            // A rate chosen here is the operator's span now; the one the IF
            // chip remembered is stale.
            self.sdrplay_wide_rate_hz = None;
            cfg.sdrplay.sample_rate_hz = rate;
            if cfg.sdrplay.bw_khz != 0 && f64::from(cfg.sdrplay.bw_khz) * 1000.0 > rate {
                cfg.sdrplay.bw_khz = 0;
            }
            cmds.push(Command::SetRadioConfig { cfg: Box::new(cfg.clone()), reopen: true });
        }
    }

    /// The receiver and filter/noise controls — the body of the RX box, and of
    /// the RX menu. See [`crate::chrome::control_row`] for `narrow`.
    ///
    /// Two rows, with the chip run breaking between them wherever [`rx_rows`]
    /// says rather than at a fixed place: what the receive row carries is the
    /// rig's business, and a run left whole under the squelch rail makes the
    /// box wider than the strip can pay for.
    fn rx_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, narrow: bool) {
        let rx_gains = self.rx_gains();
        let bar_gains = self.bar_gains();
        let front_chips = self.front_chips();
        let chips = rx_chips(
            self.state.rx[0].mode,
            self.elad_monitor_chips(),
            self.heard_audio_is_the_rigs(),
        );
        // A menu column wraps its rows and is as wide as the menu around it,
        // so there is nothing to balance there: the run stays whole, under the
        // squelch rail, in the order it has always had.
        let lifted = if narrow { 0 } else { self.rx_rows(ui).lifted };
        // Receiver: volume, RF gain, AGC and the manual gain it falls back to,
        // then as much of the chip run as this row has been given.
        crate::chrome::control_row(ui, narrow, |ui| {
            let mut vol = self.state.rx[0].volume;
            // A speaker for the word: narrower, and the gain rails beside it
            // need the room (HDZ 2026-11-09: "statt Lautstärke ein Icon").
            level_label(ui, VOL_ICON).on_hover_text(tr!("topbar-vol"));
            if crate::chrome::slider_wheel(
                crate::chrome::slider(ui, Slider::new(&mut vol, 0.0..=1.0).show_value(false)),
                &mut vol,
                0.0..=1.0,
                0.01,
            )
            .changed()
            {
                self.state.rx[0].volume = vol; // optimistic echo
                cmds.push(Command::SetVolume { rx: RxId::Main, v: vol });
            }
            for g in &bar_gains {
                // An RX-888's tuner gain is read from and written to where
                // Settings → Radio keeps it ([`Self::rx888_tuner_value`]), and
                // carries a hint of its own.
                let tuner = self.is_rx888_tuner(&g.name);
                let mut db = tuner
                    .then(|| self.rx888_tuner_value(&g.name))
                    .flatten()
                    .or_else(|| {
                        self.state.gains.iter().find(|(n, _)| *n == g.name).map(|(_, d)| *d)
                    })
                    .unwrap_or(g.min_db);
                // A PlutoSDR in one of its attack modes owns its own gain
                // register: the AD9361 ignores a gain written while its AGC
                // runs, so the rail is drawn inert and says why rather than
                // looking broken (issue #417).
                let hardware_agc = self.hardware_agc_owns(&g.name);
                if tuner {
                    let hint = if hardware_agc {
                        tr!("topbar-rx888-tuner-auto-hint")
                    } else {
                        tr!("topbar-rx888-tuner-hint")
                    };
                    let label = gain_label(&g.name, rx_gains.len());
                    if gain_rail(ui, narrow, g, &label, &hint, hardware_agc, None, &mut db).moved {
                        self.set_rx888_tuner(cmds, &g.name, db);
                    }
                    continue;
                }
                let mut hint = tr!("topbar-rx-gain-hint", stage = g.name.to_string());
                // A stage counted in steps rather than decibels — an RSP's
                // LNA state, an Airspy's place on its gain curve, a
                // SpyServer's index into the far end's table. Say so, because
                // the bare number on the rail otherwise reads as decibels for
                // want of anything saying it is not. Deliberately without a
                // direction of travel: every one of these is carried so that
                // right is more gain, but what 0 means differs between them.
                if g.unit == GainUnit::Step {
                    hint.push_str(&tr!("topbar-counted-steps-not-decibels-what"));
                }
                if rx_gains.len() > bar_gains.len() {
                    hint.push_str(&tr!("topbar-rx-gain-stages", n = rx_gains.len()));
                }
                if hardware_agc {
                    hint.push('\n');
                    hint.push_str(&if self.pluto_agc_owns_gain(&g.name) {
                        tr!("topbar-plutosdr-s-own-agc-setting")
                    } else {
                        tr!("topbar-tuner-agc-owns-gain")
                    });
                }
                // An RSP's LNA label is also the switch for its automatic
                // LNA: a click turns the loop on or off, and the label is lit
                // while it runs. The rail stays live either way — it shows the
                // state the loop is in, and moving it sets the most gain the
                // loop may use.
                // Why: KC2RGW 2026-11-23: "Instead of the Auto button can it
                //      be a click on LNA to activate, highlight LNA when
                //      active".
                let auto_lna = self.sdrplay_auto_lna(&g.name);
                if auto_lna.is_some() {
                    hint.push('\n');
                    hint.push_str(&tr!("topbar-sdrplay-auto-lna-hint"));
                }
                let label = gain_label(&g.name, rx_gains.len());
                let rail = gain_rail(ui, narrow, g, &label, &hint, hardware_agc, auto_lna, &mut db);
                if rail.label_clicked
                    && let Some(on) = auto_lna
                {
                    self.set_sdrplay_auto_lna(cmds, !on);
                }
                if rail.moved {
                    // Optimistic echo so the knob tracks the drag instead
                    // of snapping back until the engine answers.
                    match self.state.gains.iter_mut().find(|(n, _)| *n == g.name) {
                        Some((_, d)) => *d = db,
                        None => self.state.gains.push((g.name.clone(), db)),
                    }
                    cmds.push(Command::SetGain { dir: Direction::Rx, element: g.name.clone(), db });
                }
            }
            for c in &front_chips {
                self.front_chip(ui, cmds, c);
            }
            self.decim_chip(ui, cmds);
            self.elad_bw_chip(ui, cmds);
            self.sdrplay_rate_chip(ui, cmds);
            self.sdrplay_if_chip(ui, cmds);
            // A cycling chip rather than a combo: a combo inside a menu
            // opens a second popup layer, and clicking it counts as
            // "outside" and closes the menu it was opened from. Four
            // settings is few enough to walk through anyway.
            //
            // Not drawn at all in FM, where the chain bypasses the AGC
            // (Mode::audio_agc) and the chip would do nothing.
            if self.state.rx[0].mode.audio_agc() {
                let agc = self.state.rx[0].agc;
                // The radio's AGC, where it is the one heard and has no Off to
                // be told: the chip walks its three presets and nothing else.
                let offer_off = !self.caps.as_ref().is_some_and(|c| c.agc_off_unavailable);
                let hover = if offer_off {
                    tr!("topbar-agc-hang-time-click-cycle")
                } else {
                    tr!("topbar-radio-s-own-agc-click")
                };
                if crate::chrome::chip(ui, agc != AgcMode::Off, format!("AGC {}", agc.tr()))
                    .on_hover_text(hover)
                    .clicked()
                {
                    cmds.push(Command::SetAgc { rx: RxId::Main, agc: agc.next_offered(offer_off) });
                }
                // With the AGC off the audio rides on this fixed gain instead.
                // It has to be here: unlevelled, the demodulator's output is
                // whatever the band handed it, and a weak SSB signal is tens of
                // dB below anything the volume control can reach. Switching the
                // AGC off seeds it from where the AGC had settled, so this
                // starts in the right place and only needs trimming.
                if agc == AgcMode::Off {
                    ui.label(tr!("topbar-man"));
                    self.manual_gain_slider(ui, cmds, !narrow);
                }
            }
            for &c in &chips[..lifted] {
                self.rx_chip(ui, cmds, c, narrow);
            }
        });
        // Filter / Noise: squelch, then whatever is left of the run — the
        // noise chips, then mute and record, the two that act on the finished
        // audio rather than on the level.
        crate::chrome::control_row(ui, narrow, |ui| {
            level_label(ui, "SQL");
            if self.rig_squelch() {
                // The radio's own gate, on the radio's own scale. The dBFS rail
                // below would be a control that does nothing here: what the
                // sound card receives has already been through the rig's
                // squelch, so a threshold on this side can close further on
                // what got through and can never open what was shut out
                // (issue #192).
                let mut sql = self.state.rig_squelch;
                if crate::chrome::slider_wheel(
                    crate::chrome::slider_readout(
                        ui,
                        sql_readout_w(ui),
                        Slider::new(&mut sql, 0.0..=1.0).show_value(true).custom_formatter(
                            |v, _| {
                                if v <= 0.001 {
                                    tr!("topbar-squelch-open")
                                } else {
                                    format!("{:.0}%", v * 100.0)
                                }
                            },
                        ),
                    ),
                    &mut sql,
                    0.0..=1.0,
                    0.01,
                )
                .on_hover_text(tr!("topbar-radio-s-own-squelch-sent"))
                .changed()
                {
                    self.state.rig_squelch = sql; // optimistic echo
                    cmds.push(Command::SetRigSquelch { frac: sql });
                }
            } else {
                let mut sql = self.state.rx[0].squelch_db;
                // What the threshold is actually compared against, so the rail
                // can be set against a number instead of hunted across. It is
                // not the S-meter's scale: that has the front end's gain taken
                // out and the calibration offset put in, and on a rig that
                // reports its own meter it is not measured here at all
                // (issue #394).
                let now = self.meters.as_ref().map(|m| m.passband_dbfs);
                let level = match now {
                    Some(p) if p.is_finite() => {
                        tr!("topbar-passband-now", dbfs = format!("{p:.0}"))
                    }
                    _ => String::new(),
                };
                if crate::chrome::slider_wheel(
                    crate::chrome::slider_readout(
                        ui,
                        sql_readout_w(ui),
                        Slider::new(
                            &mut sql,
                            sdroxide_types::SQUELCH_OPEN_DB..=sdroxide_types::SQUELCH_CLOSED_DB,
                        )
                        .show_value(true)
                        .custom_formatter(|v, _| {
                            if v <= (sdroxide_types::SQUELCH_OPEN_DB + 1.0) as f64 {
                                tr!("topbar-off")
                            } else {
                                format!("{v:.0}")
                            }
                        }),
                    ),
                    &mut sql,
                    sdroxide_types::SQUELCH_OPEN_DB..=sdroxide_types::SQUELCH_CLOSED_DB,
                    1.0,
                )
                .on_hover_text(tr!("topbar-squelch-hint", level = level.to_string()))
                .changed()
                {
                    self.state.rx[0].squelch_db = sql; // optimistic echo
                    cmds.push(Command::SetSquelch { rx: RxId::Main, db: sql });
                }
            }
            for &c in &chips[lifted..] {
                self.rx_chip(ui, cmds, c, narrow);
            }
        });
        if narrow {
            // The filter rows, the engine picker and the recording rows the
            // chips above cannot open from inside a menu.
            self.filter_controls(ui, cmds);
            self.nr_controls(ui, cmds);
            if chips.contains(&RxChip::Apf) && !self.heard_audio_is_the_rigs() {
                self.apf_controls(ui, cmds);
            }
            self.rec_controls(ui, cmds);
        }
    }

    fn manual_gain_slider(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, strip: bool) {
        let mut db = self.state.rx[0].manual_gain_db;
        let resp = ui
            .scope(|ui| {
                if strip {
                    ui.spacing_mut().slider_width = STRIP_RAIL_W;
                }
                crate::chrome::slider_wheel(
                    crate::chrome::slider_readout(
                        ui,
                        value_field_w(ui, RAIL_READOUT),
                        Slider::new(&mut db, 0.0..=sdroxide_types::MAX_MANUAL_GAIN_DB)
                            .step_by(1.0)
                            .fixed_decimals(0),
                    ),
                    &mut db,
                    0.0..=sdroxide_types::MAX_MANUAL_GAIN_DB,
                    1.0,
                )
            })
            .inner
            .on_hover_text(tr!("topbar-manual-audio-gain-used-while"));
        if resp.changed() {
            self.state.rx[0].manual_gain_db = db; // optimistic echo
            cmds.push(Command::SetManualGain { rx: RxId::Main, db });
        }
    }

    /// A chip that appears only once the receiver's settings differ from the
    /// mode's own defaults, and puts them back when clicked.
    ///
    /// The engine remembers what the operator changes while a mode is selected
    /// (see [`sdroxide_types::ModeProfile`]); this is the way back, next to the
    /// controls it concerns rather than buried in Settings. Nothing is drawn
    /// when the mode is sitting on its defaults, so the chip's presence is
    /// itself the "something here is yours and not the mode's" signal — but
    /// its room is kept either way ([`RxChip::Defaults`]), so the box is the
    /// same width with it as without.
    fn mode_defaults_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let rx = &self.state.rx[0];
        let defaults = rx.mode.default_profile();
        // Nothing to offer when the mode is sitting on its own values; the
        // chip's presence is the "something here is yours" signal.
        if defaults.agrees_with(rx) {
            return;
        }
        let same = |a: f32, b: f32| a.to_bits() == b.to_bits();
        let mut changed: Vec<String> = Vec::new();
        if defaults.agc != Some(rx.agc) {
            changed.push(tr!("topbar-changed-agc"));
        }
        if !defaults.agc_max_gain_db.is_some_and(|v| same(v, rx.agc_max_gain_db)) {
            changed.push(tr!("topbar-max-gain"));
        }
        if !defaults.manual_gain_db.is_some_and(|v| same(v, rx.manual_gain_db)) {
            changed.push(tr!("topbar-manual-gain"));
        }
        if !defaults.squelch_db.is_some_and(|v| same(v, rx.squelch_db)) {
            changed.push(tr!("topbar-changed-squelch"));
        }
        if defaults.noise_reduction != Some(rx.noise_reduction) {
            changed.push(tr!("topbar-noise-reduction"));
        }
        if defaults.auto_notch != Some(rx.auto_notch) {
            changed.push(tr!("topbar-changed-auto-notch"));
        }
        if defaults.wfm_stereo != Some(rx.wfm_stereo) {
            changed.push(tr!("topbar-changed-stereo"));
        }
        if defaults.binaural != Some(rx.binaural) {
            changed.push(tr!("topbar-changed-binaural"));
        }
        if defaults.cw_peak != Some(rx.cw_peak) {
            changed.push(tr!("topbar-changed-cw-peak"));
        }
        if changed.is_empty() {
            return;
        }
        let mode = rx.mode;
        let hover = tr!("topbar-mode-defaults", mode = mode.label(), changed = changed.join(", "));
        let side = defaults_chip_side(ui);
        if crate::chrome::chip_reset(ui, egui::vec2(side, side)).on_hover_text(hover).clicked() {
            cmds.push(Command::ResetModeDefaults { mode: Some(mode) });
        }
    }

    /// Draw one chip of the RX box's run. Which row it lands on is [`rx_rows`]'s
    /// business; what the chip does is here. `narrow` is the menu column, where
    /// the NR chip stands in for a picker that cannot be opened from inside a
    /// menu.
    fn rx_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, chip: RxChip, narrow: bool) {
        // A chip that would open a popup is not drawn in a menu column at all;
        // its rows are inlined below instead. See [`RxChip::inlined_in_a_menu`].
        if narrow && chip.inlined_in_a_menu() {
            return;
        }
        match chip {
            RxChip::Bw => self.bw_button(ui, cmds),
            RxChip::Nb => {
                let nb = self.state.noise_blanker;
                if crate::chrome::chip(ui, nb, "NB")
                    .on_hover_text(tr!("topbar-impulse-noise-blanker"))
                    .clicked()
                {
                    cmds.push(Command::SetNoiseBlanker(!nb));
                }
            }
            RxChip::Anc => {
                // Auto-notch — cancels constant tones (heterodynes / carriers).
                let anc = self.state.rx[0].auto_notch;
                if crate::chrome::chip(ui, anc, "ANC")
                    .on_hover_text(tr!("topbar-auto-notch-cancel-constant-tone"))
                    .clicked()
                {
                    self.state.rx[0].auto_notch = !anc; // optimistic echo
                    cmds.push(Command::SetAutoNotch { rx: RxId::Main, on: !anc });
                }
            }
            RxChip::Nr => {
                // Noise reduction. The chip says only whether it is in circuit; the
                // picker behind it chooses which of the five engines and how hard.
                // A cycling chip was fine at seven states and two engines; at
                // sixteen and five it is a dozen clicks to cross, and which engine
                // to use is a considered choice rather than something to walk past
                // on the way to the one you wanted.
                if narrow {
                    // This row is itself inside the RX menu on a compact layout, and
                    // a popup opened from a popup counts as a click outside the
                    // first and closes it (see `sub_mode_picker`). So here the chip
                    // rides the strength and the picker is inlined below.
                    let nr = self.state.rx[0].noise_reduction;
                    let hover = match nr.engine() {
                        Some(e) => {
                            tr!("topbar-nr-cycle-hint", strength = nr.tr(), engine = e.name())
                        }
                        None => tr!("topbar-noise-reduction-off-click-switch").to_string(),
                    };
                    let lit = nr_menu_works(&self.state.rx[0]);
                    if crate::chrome::chip(ui, lit, "NR").on_hover_text(hover).clicked() {
                        let next = if nr.is_on() {
                            nr.next()
                        } else {
                            self.view.nr_last.unwrap_or(NrLevel::RnnLow)
                        };
                        if next.is_on() {
                            self.view.nr_last = Some(next);
                        }
                        self.state.rx[0].noise_reduction = next; // optimistic echo
                        cmds.push(Command::SetNoiseReduction { rx: RxId::Main, level: next });
                    }
                } else {
                    self.nr_button(ui, cmds);
                }
            }
            RxChip::Bin => {
                // Binaural audio: the passband spread across the two ears, so
                // that pitch becomes direction. The hover text says what it is
                // for rather than what it does — an operator who has not met a
                // binaural receiver has no reason to guess that a stereo
                // effect is a copying aid — and it says something different in
                // CW and SSB, because what it buys is a different thing in
                // each.
                let on = self.state.rx[0].binaural;
                let sub = self.state.sub_rx_enabled;
                let cw = self.state.rx[0].mode == Mode::Cw;
                let chip = ui
                    .add_enabled_ui(!sub, |ui| crate::chrome::chip(ui, on && !sub, "BIN"))
                    .inner
                    .on_hover_text(if sub {
                        tr!("topbar-binaural-audio-not-while-sub")
                    } else if on {
                        tr!("topbar-binaural-audio-passband-spread-across")
                    } else if cw {
                        tr!("topbar-binaural-cw-spread-passband-across")
                    } else {
                        tr!("topbar-binaural-audio-spread-passband-across")
                    });
                if chip.clicked() {
                    self.state.rx[0].binaural = !on; // optimistic echo
                    cmds.push(Command::SetBinaural { rx: RxId::Main, on: !on });
                }
            }
            RxChip::Mute => {
                let muted = self.state.rx[0].muted;
                if crate::chrome::chip_accent(
                    ui,
                    muted,
                    tr!("topbar-mute"),
                    crate::theme::ALERT(),
                    Color32::WHITE,
                )
                .clicked()
                {
                    cmds.push(Command::SetMute { rx: RxId::Main, muted: !muted });
                }
            }
            RxChip::Apf => {
                // The CW peak filter: lit while it is on; the click opens its
                // switch, width and lift. Greyed, saying why, where what is
                // heard is the rig's own audio — the filter runs on the audio
                // demodulated here and would silently do nothing there.
                let peak = self.state.rx[0].cw_peak;
                if self.heard_audio_is_the_rigs() {
                    crate::chrome::chip_enabled(ui, false, peak.on, "APF")
                        .on_disabled_hover_text(tr!("topbar-apf-rig-audio-hover"));
                } else {
                    let hover = if peak.on {
                        tr!(
                            "topbar-apf-on-hover",
                            width = format!("{:.0}", peak.width_hz),
                            gain = format!("{:.0}", peak.gain_db)
                        )
                    } else {
                        tr!("topbar-apf-off-hover")
                    };
                    let resp = crate::chrome::chip(ui, peak.on, "APF").on_hover_text(hover);
                    self.apf_popup(ui, cmds, &resp);
                }
            }
            RxChip::Rec => {
                // Two things can be recorded and they are not the same thing:
                // the audio of a QSO, and the band the receiver is hearing. The
                // chip lights while either is running and opens a picker for
                // both, rather than being a toggle for whichever one somebody
                // decided was the default (issue #217).
                let audio = self.state.recording;
                let iq = self.state.iq_recording;
                // Armed but between transmissions is not the same as recording,
                // so the label carries it rather than the light: the chip lights
                // while a file is actually being written.
                let auto = self.rec_gate_s.is_some();
                let hover = match (&self.state.recording_file, &self.state.iq_recording_file) {
                    (Some(a), Some(q)) => {
                        tr!("topbar-recording-both", audio = a.to_string(), iq = q.to_string())
                    }
                    (Some(a), None) => tr!("topbar-recording-audio", audio = a.to_string()),
                    (None, Some(q)) => tr!("topbar-recording-iq", iq = q.to_string()),
                    (None, None) if auto => {
                        tr!("topbar-auto-record-armed", secs = self.rec_gate_s.unwrap_or(0))
                    }
                    (None, None) => tr!("topbar-record-audio-raw-i-q").to_string(),
                };
                // The label stays "REC": the chip's width is reserved for it
                // ([`RxChip::width_label`]) and "REC AUTO" pushed the RX strip
                // off the screen. Armed but between transmissions is said with
                // a steady accent outline; a file actually being written fills
                // the chip and the fill *breathes*, so "armed, waiting" and
                // "recording now" are told apart at a glance without the label.
                let lit = audio || iq;
                let fill =
                    if lit { rec_chip_fill(ui.input(|i| i.time)) } else { crate::theme::ALERT() };
                let rec = crate::chrome::chip_accent(ui, lit, "REC", fill, Color32::WHITE)
                    .on_hover_text(hover);
                if auto && !lit {
                    ui.painter().rect_stroke(
                        rec.rect.shrink(0.5),
                        0.0,
                        egui::Stroke::new(1.2, crate::theme::ALERT()),
                        egui::StrokeKind::Inside,
                    );
                }
                self.rec_popup(ui, cmds, &rec);
            }
            RxChip::Mic => {
                // Lit while the operator hears their own microphone over:
                // the inverse of `CatConfig::elad_mute_on_radio_ptt`. Saved
                // without a reopen; the engine reads it live.
                let lit = self.radio_cfg.as_ref().is_some_and(|r| !r.cat.elad_mute_on_radio_ptt);
                let resp = crate::chrome::chip(ui, lit, super::duo_power::MIC_CHIP)
                    .on_hover_text(super::duo_power::monitor_hover(0, lit));
                if resp.clicked()
                    && let Some(cfg) = self.radio_cfg.as_mut()
                {
                    cfg.cat.elad_mute_on_radio_ptt = lit;
                    cmds.push(Command::SetRadioConfig {
                        cfg: Box::new(cfg.clone()),
                        reopen: false,
                    });
                }
            }
            RxChip::Stereo => {
                // WFM broadcast stereo: lit while a 19 kHz pilot is locked,
                // click to force mono. Only WFM has a pilot to find.
                let rx0 = &self.state.rx[0];
                let want = rx0.wfm_stereo;
                let locked = self.meters.as_ref().is_some_and(|m| m.stereo);
                // Stereo yields to noise reduction and the auto-notch (they
                // would comb the matrix), and the chip has to say so: otherwise
                // it reads as "no pilot" on a station that has one.
                let yields = rx0.noise_reduction.is_on()
                    || (rx0.auto_notch && rx0.mode.auto_notch_applies());
                let playback = self.state.playback.as_ref();
                let hover = if !want {
                    tr!("topbar-wfm-stereo-forced-off-click")
                } else if yields {
                    tr!("topbar-stereo-yields-hint")
                } else if locked && playback.is_some() {
                    tr!("topbar-stereo-playback-hint")
                } else if locked {
                    tr!("topbar-wfm-stereo-pilot-locked-click")
                } else if playback.is_some_and(|p| p.channels < 2) {
                    tr!("topbar-stereo-mono-recording-hint")
                } else {
                    tr!("topbar-wfm-stereo-automatic-no-pilot")
                };
                if crate::chrome::chip(ui, want && locked, "ST").on_hover_text(hover).clicked() {
                    self.state.rx[0].wfm_stereo = !want; // optimistic echo
                    cmds.push(Command::SetWfmStereo { rx: RxId::Main, on: !want });
                }
            }
            RxChip::Rds => {
                // RDS: what the station says about itself on its 57 kHz data
                // subcarrier. Lit while data is actually arriving, so the chip
                // answers "does this station carry it?" without opening
                // anything. Decoding runs whether or not the window is open.
                let rds = self.rds.as_ref().is_some_and(|r| r.sync);
                let hover = match self.rds.as_ref().and_then(|r| r.ps.clone()) {
                    Some(ps) if rds => tr!("topbar-rds-hover", ps = ps.to_string()),
                    _ if rds => tr!("topbar-rds-data-arriving-click-see").to_string(),
                    _ => tr!("topbar-rds-no-data-station-click").to_string(),
                };
                if crate::chrome::chip(ui, rds, "RDS").on_hover_text(hover).clicked() {
                    self.show_rds = !self.show_rds;
                }
            }
            RxChip::Drm => {
                // DRM: lit once the decoder is actually producing audio, not merely
                // holding sync on a carrier, so the chip answers "is this station
                // being decoded?" at a glance. The window behind it says where the
                // chain stopped when the answer is no.
                let d = self.drm.as_ref();
                let decoding = d.is_some_and(|d| d.decoding());
                let hover = match d {
                    Some(d) if decoding && !d.service.label.is_empty() => {
                        tr!("topbar-drm-hover", service = d.service.label.to_string())
                    }
                    Some(_) if decoding => tr!("topbar-drm-decoding-click-details").to_string(),
                    // Locked and reading the multiplex, and silent: the one
                    // dark-chip state that is not a signal problem.
                    Some(d) if d.locked && !d.service.codec_supported => match d.service.codec {
                        Some(c) => {
                            tr!("topbar-drm-no-codec", summary = d.summary(), codec = c.label())
                        }
                        None => tr!("topbar-drm-state", summary = d.summary()),
                    },
                    Some(d) => tr!("topbar-drm-state", summary = d.summary()),
                    None => tr!("topbar-drm-click-decoder-s-state").to_string(),
                };
                if crate::chrome::chip(ui, decoding, "DRM").on_hover_text(hover).clicked() {
                    self.show_drm = !self.show_drm;
                }
            }
            RxChip::Hd => {
                // The same reading as the DRM chip beside it: is this station
                // being decoded? The window says where the chain stopped when
                // the answer is no. `decoding` needs the audio, not just the
                // lock, because holding sync on a silent multiplex is a real
                // and confusing state.
                let d = self.hd.as_ref();
                let decoding = d.is_some_and(|d| d.decoding());
                let hover = match d {
                    Some(d) if decoding && !d.station_name.is_empty() => {
                        tr!("topbar-hd-hover", station = d.station_name.to_string())
                    }
                    Some(_) if decoding => {
                        tr!("topbar-hd-radio-decoding-click-details").to_string()
                    }
                    Some(d) => tr!("topbar-hd-state", summary = d.summary()),
                    None => tr!("topbar-hd-radio-click-decoder-s").to_string(),
                };
                if crate::chrome::chip(ui, decoding, "HD").on_hover_text(hover).clicked() {
                    self.show_hd = !self.show_hd;
                }
            }
            RxChip::Defaults => self.mode_defaults_chip(ui, cmds),
            RxChip::Tone => {
                // CTCSS/DCS: what is coming in, and optionally what has to be
                // present before the audio opens. Only NFM carries either.
                self.tone_button(ui, cmds);
            }
        }
    }

    /// The NR chip and the picker behind it: which denoiser, and how hard.
    /// Fades out on its own, like the tone popup.
    ///
    /// The chip's label is the bare "NR" whatever is running: lit or not, it
    /// answers "is noise reduction in circuit?" and nothing else. A label that
    /// grew to "NR DFNR High" and shrank to "NR" changed width — and so moved
    /// every chip beside it — each time the engine or the strength changed.
    /// Which of the two is running is one click away, in the picker itself.
    /// The BW chip: the receive filter's width, and the popup that sets it.
    fn bw_button(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let rx0 = self.state.rx[0];
        let btn =
            crate::chrome::chip(ui, false, bw_chip_label(rx0.mode, rx0.filter_lo, rx0.filter_hi))
                .on_hover_text(bw_chip_hint(rx0.mode, rx0.filter_lo, rx0.filter_hi));

        let popup_id = egui::Popup::default_response_id(&btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.bw_popup_since);
        let resp = egui::Popup::from_toggle_button_response(&btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                ui.set_max_width(300.0);
                self.filter_controls(ui, cmds);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            // An open preset editor holds the popup too: the operator may be
            // typing with the pointer elsewhere, and the fade would take the
            // fields away mid-edit.
            if r.response.contains_pointer() || self.preset_edit.is_some() {
                self.bw_popup_since = Some(now);
            }
        }
        // A popup closed with the editor open (a click outside) drops the
        // edit, so the next open shows the chips, not a stale editor.
        if !egui::Popup::is_id_open(ui.ctx(), popup_id) {
            self.preset_edit = None;
        }
    }

    /// Send a passband to the main receiver, clamped to what the mode allows.
    ///
    /// One route for the presets, the width field and the two edge fields, so
    /// none of them can reach a shape the others cannot — the same floor and
    /// ceiling the panadapter's grips enforce.
    fn set_rx_filter(&mut self, lo: f32, hi: f32, cmds: &mut Vec<Command>) {
        let max = self.state.rx[0].mode.max_filter_hz();
        let lo = lo.clamp(-max, max);
        let hi = hi.clamp(-max, max);
        // 50 Hz, the floor the waterfall grips hold to, so the passband cannot
        // be typed shut from here either.
        let (lo, hi) = if hi - lo < crate::input::MIN_FILTER_HZ {
            (lo, lo + crate::input::MIN_FILTER_HZ)
        } else {
            (lo, hi)
        };
        (self.state.rx[0].filter_lo, self.state.rx[0].filter_hi) = (lo, hi); // optimistic echo
        cmds.push(Command::SetFilter { rx: RxId::Main, lo, hi });
    }

    /// The receive filter in numbers: the mode's presets, a width, and the two
    /// edges.
    ///
    /// The panadapter's grips are the quick way to set a passband and the only
    /// way to place one by eye against what is actually on the band. They are
    /// not a way to reach an exact figure — a drag lands on whatever pixel the
    /// pointer was over, so 2700 Hz is a matter of overshooting and
    /// undershooting until the readout agrees (issue #371). These fields are
    /// the other half: type the number, or take the width the mode is
    /// conventionally worked at.
    fn filter_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let rx0 = self.state.rx[0];
        let mode = rx0.mode;
        let max = mode.max_filter_hz();
        // ISB's two edges move together like AM's, but what they set is the
        // width of *each* sideband: the two are separate transmissions and one
        // goes to each ear, so "2.7 kHz" means 2.7 kHz in either ear and
        // 5.4 kHz of spectrum.
        let per_sideband = mode == Mode::Isb;

        // An editor left open on another mode's chip has nothing to edit here.
        if self.preset_edit.as_ref().is_some_and(|e| e.mode != mode) {
            self.preset_edit = None;
        }
        let presets = sdroxide_types::filter_presets_with(mode, &self.filter_presets);
        if !presets.is_empty() {
            crate::chrome::menu_caption(ui, &tr!("topbar-presets"));
            ui.horizontal_wrapped(|ui| {
                for (slot, (label, plo, phi)) in presets.into_iter().enumerate() {
                    let (plo, phi) = preset_edges(mode, plo, phi, self.cw_pitch_hz());
                    let on = (rx0.filter_lo - plo).abs() < 1.0 && (rx0.filter_hi - phi).abs() < 1.0;
                    let hint = if per_sideband {
                        tr!(
                            "topbar-binaural-preset",
                            preset = label.clone(),
                            lo = format!("{plo:.0}"),
                            hi = format!("{phi:.0}")
                        )
                    } else {
                        format!("{plo:.0} … {phi:.0} Hz")
                    };
                    let hint = format!("{hint}\n{}", tr!("topbar-preset-right-click"));
                    let resp = crate::chrome::chip(ui, on, label.as_str()).on_hover_text(hint);
                    if resp.clicked() {
                        self.set_rx_filter(plo, phi, cmds);
                    }
                    if resp.secondary_clicked() {
                        self.preset_edit = Some(PresetEdit { mode, slot, label, lo: plo, hi: phi });
                    }
                }
            });
            self.preset_editor(ui, cmds);
        }

        crate::chrome::menu_caption(
            ui,
            &if per_sideband { tr!("topbar-width-per-sideband") } else { tr!("topbar-width") },
        );
        ui.horizontal(|ui| {
            let mut w = filter_width_hz(mode, rx0.filter_lo, rx0.filter_hi);
            let resp = ui
                .add_sized(
                    [90.0, 22.0],
                    DragValue::new(&mut w)
                        .speed(10)
                        .range(crate::input::MIN_FILTER_HZ..=2.0 * max)
                        .suffix(" Hz"),
                )
                .on_hover_text(tr!("topbar-passband-width-hertz-type-drag"));
            if resp.changed() {
                let (lo, hi) = width_to_edges(mode, rx0.filter_lo, rx0.filter_hi, w);
                self.set_rx_filter(lo, hi, cmds);
            }
        });

        crate::chrome::menu_caption(ui, &tr!("topbar-edges"));
        ui.horizontal(|ui| {
            let mut lo = rx0.filter_lo;
            let mut hi = rx0.filter_hi;
            let lo_changed = ui
                .add_sized([70.0, 22.0], DragValue::new(&mut lo).speed(10).range(-max..=max))
                .on_hover_text(tr!("topbar-low-edge-hz-carrier"))
                .changed();
            let hi_changed = ui
                .add_sized([70.0, 22.0], DragValue::new(&mut hi).speed(10).range(-max..=max))
                .on_hover_text(tr!("topbar-high-edge-hz-carrier"))
                .changed();
            if lo_changed || hi_changed {
                let (lo, hi) = if mode.filter_symmetric() {
                    // A channel about the carrier: whichever edge was typed
                    // sets the half width and the other follows (issue #256),
                    // the same rule the panadapter grips follow.
                    let half = if hi_changed { hi.abs() } else { lo.abs() }.clamp(25.0, max);
                    (-half, half)
                } else {
                    (
                        lo.min(hi - crate::input::MIN_FILTER_HZ),
                        hi.max(lo + crate::input::MIN_FILTER_HZ),
                    )
                };
                self.set_rx_filter(lo, hi, cmds);
            }
        });
    }

    /// The editor a right-click on a preset chip opens, under the chips: the
    /// chip's label and its two edges. Saving keeps it in
    /// `filter_presets.json` in place of the built-in and selects it; Reset
    /// puts the built-in back.
    ///
    /// Drawn inside the BW popup rather than as a menu of its own, so typing
    /// into it is not a click outside the popup that would close both.
    fn preset_editor(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let Some(edit) = self.preset_edit.as_mut() else { return };
        let mode = edit.mode;
        let max = mode.max_filter_hz();
        let custom = self.filter_presets.iter().any(|c| c.mode == mode && c.slot == edit.slot);
        let (mut save, mut reset, mut cancel, mut take) = (false, false, false, false);

        crate::chrome::menu_caption(ui, &tr!("topbar-preset-edit"));
        ui.horizontal(|ui| {
            ui.label(tr!("topbar-preset-label"));
            ui.add_sized([90.0, 22.0], egui::TextEdit::singleline(&mut edit.label).char_limit(8))
                .on_hover_text(tr!("topbar-preset-label-hint"));
        });
        ui.horizontal(|ui| {
            ui.label(tr!("topbar-preset-lo"));
            ui.add_sized([70.0, 22.0], DragValue::new(&mut edit.lo).speed(10).range(-max..=max))
                .on_hover_text(tr!("topbar-low-edge-hz-carrier"));
            ui.label(tr!("topbar-preset-hi"));
            ui.add_sized([70.0, 22.0], DragValue::new(&mut edit.hi).speed(10).range(-max..=max))
                .on_hover_text(tr!("topbar-high-edge-hz-carrier"));
        });
        ui.horizontal_wrapped(|ui| {
            take = ui
                .button(tr!("topbar-preset-use-current"))
                .on_hover_text(tr!("topbar-preset-use-current-hint"))
                .clicked();
            save = ui.button(tr!("topbar-preset-save")).clicked();
            if custom {
                reset = ui
                    .button(tr!("topbar-preset-reset"))
                    .on_hover_text(tr!("topbar-preset-reset-hint"))
                    .clicked();
            }
            cancel = ui.button(tr!("topbar-preset-cancel")).clicked();
        });

        if take {
            edit.lo = self.state.rx[0].filter_lo;
            edit.hi = self.state.rx[0].filter_hi;
        }
        if save {
            let (lo, hi) = preset_shape(mode, edit.lo, edit.hi);
            let label = match edit.label.trim() {
                "" => mode.filter_presets()[edit.slot].0.to_string(),
                l => l.to_string(),
            };
            let preset =
                sdroxide_types::CustomFilterPreset { mode, slot: edit.slot, label, lo, hi };
            match self.filter_presets.iter_mut().find(|c| c.mode == mode && c.slot == edit.slot) {
                Some(c) => *c = preset,
                None => self.filter_presets.push(preset),
            }
            self.preset_edit = None;
            crate::app::persist::persist_filter_presets(&self.filter_presets);
            let (lo, hi) = preset_edges(mode, lo, hi, self.cw_pitch_hz());
            self.set_rx_filter(lo, hi, cmds);
        } else if reset {
            let slot = edit.slot;
            self.filter_presets.retain(|c| !(c.mode == mode && c.slot == slot));
            self.preset_edit = None;
            crate::app::persist::persist_filter_presets(&self.filter_presets);
        } else if cancel {
            self.preset_edit = None;
        }
    }

    fn nr_button(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let nr = self.state.rx[0].noise_reduction;
        let hover = match nr.engine() {
            Some(e) => tr!("topbar-nr-hover", strength = nr.tr(), engine = e.name()),
            None => tr!("topbar-noise-reduction-voice-off-click").to_string(),
        };
        // Lit while anything in its picker works on the audio (see
        // [`nr_menu_works`]), so a filter left running is never hidden behind
        // a dark chip.
        // Why: HDZ 2026-11-10: "NR muss leuchten, wenn SK an ist, nicht aus
        //      lassen".
        let lit = nr_menu_works(&self.state.rx[0]);
        let btn = crate::chrome::chip(ui, lit, "NR").on_hover_text(hover);

        let popup_id = egui::Popup::default_response_id(&btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.nr_popup_since);
        let resp = egui::Popup::from_toggle_button_response(&btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                // Wide enough that the SK row — chip, three times, width, place
                // and reset — stays on one line.
                // Why: HDZ 2026-11-10: "mach den Dialog ausreichend breit".
                ui.set_min_width(NR_POPUP_MIN_W);
                self.nr_controls(ui, cmds);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            // Hovering the popup keeps it up: the fade is for a menu left open
            // and forgotten, not one being read.
            if r.response.contains_pointer() {
                self.nr_popup_since = Some(now);
            }
        }
    }

    /// True for a front end that hands us demodulated audio — a rig on a sound
    /// card, and a transceiver feeding a separate panadapter. What is heard
    /// then is the rig's own audio, not audio demodulated here, so a filter
    /// that works on the demodulated audio (the CW peak) has nothing to act on.
    fn heard_audio_is_the_rigs(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.audio_mode || c.rx_audio_external)
    }

    /// The CW peak (APF) popup behind its chip: on/off, width and lift, on
    /// [`sdroxide_types::RxState::cw_peak`].
    fn apf_popup(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, btn: &egui::Response) {
        let popup_id = egui::Popup::default_response_id(btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.apf_popup_since);
        let resp = egui::Popup::from_toggle_button_response(btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                ui.set_max_width(250.0);
                self.apf_controls(ui, cmds);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.apf_popup_since = Some(now);
            }
        }
    }

    /// The rows inside the APF popup, and inlined in a menu column: the switch,
    /// the width and the lift. Sent only when something changed, so the filter
    /// is retuned only then.
    fn apf_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        crate::chrome::menu_caption(ui, &tr!("topbar-caption-cw-peak"));
        let mut peak = self.state.rx[0].cw_peak;
        let before = peak;
        ui.horizontal(|ui| {
            crate::chrome::checkbox(ui, &mut peak.on, tr!("topbar-apf-on"));
            ui.label(RichText::new(tr!("topbar-apf-width")).size(11.0));
            ui.add(
                egui::DragValue::new(&mut peak.width_hz)
                    .speed(1.0)
                    .range(sdroxide_types::CwPeak::WIDTH_HZ_RANGE)
                    .suffix(" Hz"),
            );
            ui.label(RichText::new(tr!("topbar-apf-gain")).size(11.0));
            ui.add(
                egui::DragValue::new(&mut peak.gain_db)
                    .speed(0.2)
                    .range(sdroxide_types::CwPeak::GAIN_DB_RANGE)
                    .suffix(" dB"),
            );
        });
        if peak != before {
            self.state.rx[0].cw_peak = peak; // optimistic echo
            // Only what was touched, so a rigctl change arriving meanwhile
            // keeps its part.
            let changed = |a: f32, b: f32| (a != b).then_some(a);
            cmds.push(Command::SetCwPeak {
                rx: RxId::Main,
                on: (peak.on != before.on).then_some(peak.on),
                width_hz: changed(peak.width_hz, before.width_hz),
                gain_db: changed(peak.gain_db, before.gain_db),
            });
        }
        ui.label(RichText::new(tr!("topbar-apf-hint")).size(10.5).color(crate::theme::gray(140)));
        ui.label(
            RichText::new(tr!("topbar-apf-remembered", mode = self.state.rx[0].mode.label()))
                .size(10.5)
                .color(crate::theme::gray(140)),
        );
    }

    /// Stop the MP3 recording when its "stop after" deadline passes. Runs once
    /// a frame; the deadline itself is armed by the REC popup's chips.
    pub(in crate::app) fn poll_recording_timer(&mut self, cmds: &mut Vec<Command>) {
        let now = crate::time::now_unix();
        // A quick clip asked for while idle is armed the first frame the
        // recording is actually running ([`rec_clip_tick`]). It has to be
        // armed after the start, not at the press: a deadline whose recording
        // is not running is dropped just below, so arming it early would clear
        // it before the recorder came up.
        let (clip, arm) = rec_clip_tick(now, self.rec_clip, self.state.recording);
        self.rec_clip = clip;
        if let Some((at, secs)) = arm {
            self.recording_stop_at = Some((at, secs));
        }
        // The preset rides along untouched: `rec_timer_tick` decides only
        // whether the deadline still stands, so keeping it out of the helper
        // keeps that decision the one pure thing it has to get right.
        let (stop_at, stop) =
            rec_timer_tick(now, self.recording_stop_at.map(|(at, _)| at), self.state.recording);
        if stop_at.is_none() {
            self.recording_stop_at = None;
        }
        if stop {
            cmds.push(Command::SetRecording(false));
        }
    }

    /// Follow the receiver's squelch while the silence auto-split is armed: a
    /// new MP3 file begins when the squelch opens, and the one running is
    /// closed after the armed number of seconds of silence (issue #546).
    ///
    /// Runs once a frame. The whole decision is [`rec_gate_tick`]'s, so that
    /// function is the one thing that has to be right.
    pub(crate) fn poll_recording_gate(&mut self, ctx: &eframe::egui::Context) {
        // An armed gate has to keep getting frames, and nothing else can be
        // relied on to ask for them: the REC popup that shows the countdown
        // draws only while it is open, and egui coalesces away any request made
        // from a panel that is not on screen. Asking here — where the decision
        // actually lives — makes the cadence the gate's own rather than a side
        // effect of the popup being open, and it is asked on the hidden-tab path
        // too, so a radio whose tab is behind another one still splits files.
        if self.rec_gate_s.is_some() {
            crate::repaint::after_ms(ctx, Self::GATE_POLL_MS);
        }
        // The engine's own squelch decision, reconstructed from the meter it
        // publishes and the settings the operator chose, exactly as the receive
        // chain computes it: the passband power over the threshold *and* the
        // tone squelch matching where one is set, or the transmitter keyed —
        // the MP3 records our own over, and the meter reads −∞ during it, so
        // counting `tx` as signal is what keeps a file open through one. A
        // missing meter reads as no signal, which arms nothing until one
        // arrives.
        // A squelch dragged fully open after arming makes every frame signal,
        // so one file would grow for ever; the gate sits idle until it is set.
        if self
            .state
            .rx
            .first()
            .is_some_and(|rx| rx.squelch_db <= sdroxide_types::SQUELCH_OPEN_DB + 0.5)
        {
            self.rec_gate = Default::default();
            return;
        }
        let signal = match (self.meters.as_ref(), self.state.rx.first()) {
            (Some(m), Some(rx)) => {
                let tone_ok = rx.tone_sql.is_none_or(|want| m.tone == Some(want));
                (m.passband_dbfs >= rx.squelch_db && tone_ok) || m.tx.is_some()
            }
            _ => false,
        };
        let (gate, start, stop) = rec_gate_tick(
            crate::time::now_unix(),
            self.rec_gate_s,
            self.state.recording,
            signal,
            self.rec_gate,
        );
        self.rec_gate = gate;
        // Sent here rather than pushed onto the frame's command vector, so a
        // radio whose tab is not on screen can be ticked as well: the
        // hidden-tab loop in `multi` has no vector of its own, and a gate that
        // only ran on a visible tab would split files for the radio the
        // operator happened to be looking at and for no other. Two commands, and
        // only on a transition, so there is nothing to gain by batching them
        // with the frame's.
        if start {
            self.ctrl.send(Command::SetRecording(true));
        }
        if stop {
            self.ctrl.send(Command::SetRecording(false));
        }
    }

    /// How often an armed silence gate asks for the next frame, so the decision
    /// runs whether or not anything is on screen drawing.
    ///
    /// A quarter second is finer than the shortest hold (2 s) and costs a
    /// repaint rather than a wake-up: egui coalesces a burst of requests into
    /// one frame, and on a quiet band nothing here redraws.
    const GATE_POLL_MS: u64 = 250;

    /// What the REC chip opens: one row per thing that can be recorded.
    ///
    /// A popup rather than a toggle because there are two answers and neither
    /// is the obvious one — an operator archiving a QSO wants the audio, one
    /// capturing a band to work on offline wants the I/Q, and the second is not
    /// reachable at all from a button that does the first (issue #217).
    fn rec_popup(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, btn: &egui::Response) {
        let popup_id = egui::Popup::default_response_id(btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.rec_popup_since);
        let resp = egui::Popup::from_toggle_button_response(btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                ui.set_max_width(300.0);
                self.rec_controls(ui, cmds);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.rec_popup_since = Some(now);
            }
        }
    }

    /// The rows inside the REC popup. Split out for the same reason
    /// [`Self::nr_controls`] is: a menu inlines them.
    fn rec_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let audio = self.state.recording;
        let iq = self.state.iq_recording;

        crate::chrome::menu_caption(ui, &tr!("topbar-record-audio"));
        ui.horizontal_wrapped(|ui| {
            if crate::chrome::chip_accent(
                ui,
                audio,
                if audio { tr!("topbar-mp3") } else { String::from("MP3") },
                crate::theme::ALERT(),
                Color32::WHITE,
            )
            .on_hover_text(tr!("topbar-what-you-hear-mp3-receiver"))
            .clicked()
            {
                cmds.push(Command::SetRecording(!audio));
            }
            // Channel layout is a property of the *next* recording — the
            // encoder is initialised with it — so it greys out while one runs.
            let mono = self.state.recording_mono;
            let mono_chip = ui
                .add_enabled_ui(!audio, |ui| crate::chrome::chip(ui, mono, tr!("topbar-mono")))
                .inner
                .on_hover_text(if mono {
                    tr!("topbar-mixed-one-channel-click-two")
                } else {
                    tr!("topbar-two-channels-rx-left-tx")
                });
            if mono_chip.clicked() {
                cmds.push(Command::SetRecordingMono(!mono));
            }
        });
        if let Some(f) = &self.state.recording_file {
            ui.label(RichText::new(f).size(9.5).color(crate::theme::CYAN_DIM()));
        }

        // Quick clip: one press records a fixed short span and stops, for a
        // sample to attach to a reception report. A separate row from "Stop
        // after" because the intent is different — a clip *starts* a recording
        // (the operator need not have one running), while the timer below only
        // gives a running recording an end. A clip asked for while idle is
        // armed by `poll_recording_timer` once the recorder has come up, so a
        // start that has not taken yet is not cleared before it runs.
        crate::chrome::menu_caption(ui, &tr!("topbar-quick-clip"));
        ui.horizontal_wrapped(|ui| {
            let now = crate::time::now_unix();
            for secs in [30u16, 60] {
                let armed = self.recording_stop_at.is_some_and(|(_, s)| s == secs);
                let pending = self.rec_clip.is_some_and(|(_, s)| s == secs);
                let label = clip_label(secs);
                let hint = if armed || pending {
                    tr!("topbar-clipping", span = clip_label(secs))
                } else {
                    tr!("topbar-record-clip", span = clip_label(secs))
                };
                if crate::chrome::chip(ui, armed || pending, label).on_hover_text(hint).clicked() {
                    // A clip is one span; it replaces any longer deadline and
                    // the auto-record gate, which would otherwise close it on
                    // the first stretch of silence.
                    // Running already, the span starts now; idle, the recording
                    // is asked for and the span is armed once it is up.
                    self.rec_gate_s = None;
                    self.rec_gate = Default::default();
                    if audio {
                        self.recording_stop_at = Some((now + i64::from(secs), secs));
                        self.rec_clip = None;
                    } else {
                        self.recording_stop_at = None;
                        self.rec_clip = Some((now, secs));
                        cmds.push(Command::SetRecording(true));
                    }
                    crate::repaint::schedule_ms(ui.ctx(), 1_000);
                }
            }
        });
        if let Some((_, secs)) = self.rec_clip {
            ui.label(
                RichText::new(tr!("topbar-starting-clip", span = clip_label(secs)))
                    .size(9.5)
                    .color(crate::theme::CYAN_DIM()),
            );
            crate::repaint::schedule_ms(ui.ctx(), 250);
        }

        // Auto-stop: "record for the next N minutes". The deadline is armed
        // here and ticked once a frame by `poll_recording_timer` — it never
        // rides the engine's SetRecording, so a stop armed for one recording
        // cannot leak into the next one the operator starts (issue #520).
        if audio {
            crate::chrome::menu_caption(ui, &tr!("topbar-stop-after"));
            ui.horizontal_wrapped(|ui| {
                let now = crate::time::now_unix();
                let mut arm: Option<(i64, u16)> = None;
                let mut cancel = false;
                for minutes in [15u16, 30, 45, 60, 90] {
                    // The deadline is stored in seconds (a quick clip is 30 s
                    // long); these presets are whole minutes.
                    let secs = minutes * 60;
                    // Which chip reads as armed is the preset the operator
                    // pressed, held for as long as the deadline stands — not
                    // whichever preset happens to match what is left of it,
                    // which is only its own for the first second.
                    let armed = self.recording_stop_at.is_some_and(|(_, s)| s == secs);
                    if crate::chrome::chip(ui, armed, format!("{minutes} min"))
                        .on_hover_text(tr!("topbar-stop-recording-after", minutes = minutes))
                        .clicked()
                    {
                        arm = Some((now + i64::from(secs), secs));
                    }
                }
                if self.recording_stop_at.is_some()
                    && crate::chrome::chip(ui, false, tr!("topbar-no-stop")).clicked()
                {
                    cancel = true;
                }
                if let Some(armed) = arm {
                    self.recording_stop_at = Some(armed);
                    // Arming one is disarming the other — the caption below says
                    // so, and it was leaving the silence gate armed. A longer
                    // timer also drops a clip still waiting to start.
                    self.rec_gate_s = None;
                    self.rec_gate = Default::default();
                    self.rec_clip = None;
                    // The countdown label below has to keep being redrawn.
                    crate::repaint::schedule_ms(ui.ctx(), 1_000);
                } else if cancel {
                    self.recording_stop_at = None;
                    self.rec_clip = None;
                }
                if let Some((at, _)) = self.recording_stop_at {
                    let left = (at - now).max(0);
                    ui.label(
                        RichText::new(tr!(
                            "topbar-stops-in",
                            time = format!("{}:{:02}", left / 60, left % 60)
                        ))
                        .size(11.0)
                        .color(crate::theme::ALERT()),
                    );
                    if left > 0 {
                        crate::repaint::schedule_ms(ui.ctx(), 1_000);
                    }
                }
            });
        }

        // Auto-record: follow the receiver's squelch and give each transmission
        // its own stamped file. Session-only, ticked once a frame by
        // `poll_recording_gate` (issue #546). The squelch is what defines
        // silence, so with it wide open there is nothing to follow and the
        // chips say so rather than arming a recorder that would never close.
        crate::chrome::menu_caption(ui, &tr!("topbar-auto-record"));
        // Two things stop it working, and both are said rather than left to a
        // recorder that quietly never starts: the squelch is the definition of
        // silence, so it has to be set; and the decision reads the receiver's
        // own passband power, which only an SDR front end publishes (a CAT
        // rig's squelch is the rig's, and its meters carry no such number).
        let squelch_open = self.state.rx[0].squelch_db <= sdroxide_types::SQUELCH_OPEN_DB + 0.5;
        let have_scale = self
            .meters
            .as_ref()
            .map(|m| m.tx.is_some() || m.passband_dbfs.is_finite())
            .unwrap_or(true);
        let block: Option<&str> = if squelch_open {
            Some(&tr!("topbar-set-squelch-auto-record-needs"))
        } else if !have_scale {
            Some(&tr!("topbar-auto-record-needs-sdr-front"))
        } else {
            None
        };
        let mut pick: Option<Option<u16>> = None;
        ui.horizontal_wrapped(|ui| {
            for (label, secs) in [
                (tr!("topbar-off"), None),
                (String::from("2 s"), Some(2u16)),
                (String::from("3 s"), Some(3)),
                (String::from("5 s"), Some(5)),
                (String::from("10 s"), Some(10)),
            ] {
                let armed = self.rec_gate_s == secs;
                let enabled = secs.is_none() || block.is_none();
                let chip = ui
                    .add_enabled_ui(enabled, |ui| crate::chrome::chip(ui, armed, label))
                    .inner
                    .on_hover_text(match secs {
                        None => tr!("topbar-stop-following-squelch").to_string(),
                        Some(s) => tr!("topbar-auto-record-hint", secs = s),
                    });
                if chip.clicked() {
                    pick = Some(secs);
                }
            }
        });
        if let Some(why) = block {
            ui.label(RichText::new(why).size(9.5).color(crate::theme::ALERT()));
        }
        if let Some(secs) = pick {
            // Arming one of the two ends disarms the other; turning this row off
            // does not, which is what [`gate_arm_clears_stop_after`] decides.
            if gate_arm_clears_stop_after(secs) {
                self.recording_stop_at = None;
                self.rec_clip = None;
            }
            self.rec_gate_s = secs;
            self.rec_gate = Default::default();
        }
        if let Some(hold) = self.rec_gate_s {
            let line = if self.state.recording {
                match self.rec_gate.silent_since {
                    Some(since) => tr!(
                        "topbar-recording-silence",
                        secs = (crate::time::now_unix() - since).max(0),
                        hold = hold.to_string()
                    ),
                    None => tr!("topbar-recording").to_string(),
                }
            } else {
                tr!("topbar-waiting-signal").to_string()
            };
            ui.label(RichText::new(line).size(9.5).color(crate::theme::CYAN_DIM()));
            // The countdown and the waiting line have to keep being redrawn.
            crate::repaint::schedule_ms(ui.ctx(), 500);
        }

        crate::chrome::menu_caption(ui, &tr!("topbar-record-spectrum"));
        // A demod-audio radio hands over audio and no I/Q, so there is nothing
        // for this to write. Said on the chip rather than hidden: an operator
        // looking for the feature has to find out that this radio has not got
        // it, not that sdroxide has not.
        let have_iq = records_iq(self.caps.as_ref(), self.state.sample_rate);
        ui.horizontal_wrapped(|ui| {
            let chip = ui
                .add_enabled_ui(have_iq || iq, |ui| {
                    crate::chrome::chip_accent(
                        ui,
                        iq,
                        if iq { tr!("topbar-i-q-wav") } else { tr!("topbar-i-q-wav-2") },
                        crate::theme::ALERT(),
                        Color32::WHITE,
                    )
                })
                .inner
                .on_hover_text(if have_iq || iq {
                    tr!("topbar-raw-spectrum-receiver-delivering-stereo")
                } else {
                    tr!("topbar-radio-hands-over-demodulated-audio")
                });
            if chip.clicked() {
                cmds.push(Command::SetIqRecording(!iq));
            }
            if iq {
                let mb = self.state.iq_recording_mb;
                let rate = self.state.sample_rate.max(1.0);
                ui.label(
                    RichText::new(iq_recording_caption(mb, rate))
                        .size(9.5)
                        .color(crate::theme::ALERT()),
                );
            } else if have_iq {
                // The bill, before it is run up rather than after: at 2.4 Msps
                // this is a gigabyte a minute.
                let mbs = self.state.sample_rate * 8.0 / f64::from(1u32 << 20);
                ui.label(
                    RichText::new(format!("{mbs:.0} MB/s"))
                        .size(9.5)
                        .color(crate::theme::CYAN_DIM()),
                )
                .on_hover_text(tr!("topbar-what-capture-costs-sample-rate"));
            }
        });
        if let Some(f) = &self.state.iq_recording_file {
            ui.label(RichText::new(f).size(9.5).color(crate::theme::CYAN_DIM()));
        }

        // The other half of the recorder: put a recording back through the
        // decoders.
        crate::chrome::menu_caption(ui, &tr!("topbar-caption-play-back"));
        ui.horizontal_wrapped(|ui| {
            let playing = self.state.playback.is_some();
            if crate::chrome::chip(ui, self.playback.show || playing, tr!("topbar-recordings-chip"))
                .on_hover_text(tr!("topbar-recordings-hint"))
                .clicked()
            {
                self.playback.open();
            }
        });
    }

    /// The engine row and the strength row. Its own function because a menu has
    /// to inline this rather than open it as a popup — see [`Self::rx_controls`].
    fn nr_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let nr = self.state.rx[0].noise_reduction;
        // From Off, an engine or a strength picks up the level that ran last;
        // with none, the least (Low, on RNNoise for a strength).
        let base = if nr.is_on() { nr } else { self.view.nr_last.unwrap_or(NrLevel::Off) };
        let pick = |app: &mut Self, cmds: &mut Vec<Command>, level: NrLevel| {
            if level.is_on() {
                app.view.nr_last = Some(level);
            }
            app.state.rx[0].noise_reduction = level; // optimistic echo
            cmds.push(Command::SetNoiseReduction { rx: RxId::Main, level });
        };

        crate::chrome::menu_caption(ui, &tr!("topbar-engine"));
        ui.horizontal_wrapped(|ui| {
            if crate::chrome::chip(ui, !nr.is_on(), "OFF")
                .on_hover_text(tr!("topbar-no-noise-reduction-decoders-never"))
                .clicked()
            {
                pick(self, cmds, NrLevel::Off);
            }
            for e in NrEngine::ALL {
                if crate::chrome::chip(ui, nr.engine() == Some(e), e.tag())
                    .on_hover_text(e.name())
                    .clicked()
                {
                    pick(self, cmds, base.with_engine(e));
                }
            }
        });

        crate::chrome::menu_caption(ui, &tr!("topbar-strength"));
        ui.horizontal_wrapped(|ui| {
            for st in NrStrength::ALL {
                // These work with NR off too: they switch it on at that strength
                // on RNNoise, which is what reaching for "Med" on a dead chip
                // means.
                if crate::chrome::chip(ui, nr.strength() == Some(st), st.tr()).clicked() {
                    pick(self, cmds, base.with_strength(st));
                }
            }
        });

        // Switched on beside whichever engine runs, not instead of it: hum is
        // not noise floor, and every engine above leaves it.
        // Why: HDZ 2026-11-10: "bau es als Minipatch ins Submenü NR ein, als
        //      zuschaltbare Engines, wenn das taugt, kann das ein eigener Patch
        //      werden".
        crate::chrome::menu_caption(ui, &tr!("topbar-nr-filters"));
        ui.horizontal_wrapped(|ui| {
            let rx = self.state.rx[0];
            if crate::chrome::chip(ui, rx.hum_filter, "HUM")
                .on_hover_text(tr!("topbar-hum-filter-hint"))
                .clicked()
            {
                self.state.rx[0].hum_filter = !rx.hum_filter; // optimistic echo
                cmds.push(Command::SetHumFilter { rx: RxId::Main, on: !rx.hum_filter });
            }
            // SK beside HUM: with its settings gone it is one switch like HUM,
            // and the row of its own it had for them has nothing left to hold.
            // Why: HDZ 2026-11-29: "der kann nur mit dieser einstellung zu
            //      Filter kommen".
            // SK: the panadapter's kurtosis guide as a filter curve on the
            // audio. One switch with one recipe — the `SK_FILTER_DEFAULT_*`
            // values, sent whole every time it goes on, so a mode profile
            // saved from the old row with other values is brought onto the
            // recipe by the first click.
            // Why: HDZ 2026-11-10: "quasi ein SK-Autofilter … tau einstellbar,
            //      0.1 ist gut".
            // Why: HDZ 2026-11-29: "den sk filter vereinfachen, der ist zu
            //      kompliziert, ich denke wir kreieren einen preset nur mit
            //      diesen parametern" — τ, open, close, width, after NR, boost
            //      and the four preset slots left the row; "tooltip nimm HDZ
            //      raus".
            if crate::chrome::chip(ui, rx.sk_filter, "SK")
                .on_hover_text(tr!("topbar-sk-filter-hint"))
                .clicked()
            {
                let on = !rx.sk_filter;
                let r = &mut self.state.rx[0]; // optimistic echo
                r.sk_filter = on;
                if on {
                    r.sk_filter_tau_s = sdroxide_types::SK_FILTER_DEFAULT_TAU_S;
                    r.sk_filter_open_s = sdroxide_types::SK_FILTER_DEFAULT_OPEN_S;
                    r.sk_filter_close_s = sdroxide_types::SK_FILTER_DEFAULT_CLOSE_S;
                    r.sk_filter_width = sdroxide_types::SK_FILTER_DEFAULT_WIDTH;
                    r.sk_filter_after_nr = sdroxide_types::SK_FILTER_DEFAULT_AFTER_NR;
                    r.sk_filter_boost_db = sdroxide_types::SK_FILTER_DEFAULT_BOOST_DB;
                }
                let r = *r;
                cmds.push(Command::SetSkFilter {
                    rx: RxId::Main,
                    on,
                    tau_s: r.sk_filter_tau_s,
                    open_s: r.sk_filter_open_s,
                    close_s: r.sk_filter_close_s,
                    width: r.sk_filter_width,
                    after_nr: r.sk_filter_after_nr,
                    boost_db: r.sk_filter_boost_db,
                });
            }
        });

        // FM-Decrackle: its own row (HDZ 2026-11-10: "baue einen Schalter in NR
        // ein und nenne es FM-Decrackle, eigene Reihe"). Acts in NFM only, so it
        // is greyed out elsewhere, as ANC is in AM.
        crate::chrome::menu_caption(ui, &tr!("topbar-fm-decrackle"));
        let nfm = self.state.rx[0].mode == Mode::Nfm;
        ui.add_enabled_ui(nfm, |ui| {
            ui.horizontal_wrapped(|ui| {
                let r = self.state.rx[0];
                let (on, deemph, dip) = (r.fm_decrackle, r.fm_deemph, r.fm_decrackle_dip);
                let mut want = None;
                if crate::chrome::chip(ui, on, tr!("topbar-fm-decrackle-chip"))
                    .on_hover_text(tr!("topbar-fm-decrackle-hint"))
                    .clicked()
                {
                    want = Some((!on, deemph, dip));
                }
                if crate::chrome::chip(ui, deemph, tr!("topbar-fm-deemph"))
                    .on_hover_text(tr!("topbar-fm-deemph-hint"))
                    .clicked()
                {
                    want = Some((on, !deemph, dip));
                }
                let (lo, hi) = sdroxide_types::FM_DECRACKLE_DIP_RANGE;
                let mut d = dip;
                if crate::chrome::slider(ui, Slider::new(&mut d, lo..=hi).fixed_decimals(2))
                    .on_hover_text(tr!("topbar-fm-decrackle-sens-hint"))
                    .changed()
                {
                    want = Some((on, deemph, d));
                }
                if let Some((on, deemph, dip)) = want {
                    let r = &mut self.state.rx[0]; // optimistic echo
                    r.fm_decrackle = on;
                    r.fm_deemph = deemph;
                    r.fm_decrackle_dip = dip;
                    cmds.push(Command::SetFmDecrackle { rx: RxId::Main, on, deemph, dip });
                }
            });
        });
    }

    /// The sub-audible readout: the CTCSS tone or DCS code being received, and a
    /// popup to require one before the audio gate opens.
    ///
    /// The chip shows what is *heard* in preference to what is *armed*, because
    /// on a monitoring receiver the tone is mostly a label — it says which
    /// repeater or system you are listening to — and the armed code is
    /// something you set once and then stop thinking about.
    fn tone_button(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let heard = self.meters.as_ref().and_then(|m| m.tone);
        let armed = self.state.rx[0].tone_sql;
        let label = match (heard, armed) {
            (Some(t), _) => t.label(),
            // Armed but silent: the dot marks it as a requirement, not a decode.
            (None, Some(t)) => format!("·{}", t.label()),
            (None, None) => tr!("topbar-tone").to_string(),
        };
        let hover = match (heard, armed) {
            (Some(h), Some(a)) if h == a => {
                tr!("topbar-tone-open", tone = h.label())
            }
            (Some(h), Some(a)) => tr!("topbar-tone-closed", heard = h.label(), wanted = a.label()),
            (Some(h), None) => tr!("topbar-tone-heard", tone = h.label()),
            (None, Some(a)) => {
                tr!("topbar-tone-nothing", tone = a.label())
            }
            (None, None) => tr!("topbar-ctcss-dcs-no-sub-audible").to_string(),
        };
        let btn = match armed {
            // Yellow while a gate is armed, so a silent receiver reads as
            // "waiting for its tone" rather than as a dead one.
            Some(_) => crate::chrome::chip_accent(
                ui,
                heard == armed,
                label,
                crate::theme::YELLOW(),
                crate::theme::INK_ON_BRIGHT(),
            ),
            None => crate::chrome::chip(ui, heard.is_some(), label),
        }
        .on_hover_text(hover);

        let popup_id = egui::Popup::default_response_id(&btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.tone_popup_since);
        let resp = egui::Popup::from_toggle_button_response(&btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                crate::chrome::menu_caption(ui, &tr!("topbar-tone-squelch"));
                self.tone_controls(ui, cmds, heard, armed);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.tone_popup_since = Some(now);
            }
        }
    }

    /// The tone picker: off, the tone being received, then the 50 CTCSS tones
    /// and the 104 DCS codes in each polarity.
    fn tone_controls(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        heard: Option<SubTone>,
        armed: Option<SubTone>,
    ) {
        let mut pick: Option<Option<SubTone>> = None;
        ui.horizontal(|ui| {
            if crate::chrome::chip(ui, armed.is_none(), "OFF")
                .on_hover_text(tr!("topbar-carrier-squelch-open-any-signal"))
                .clicked()
            {
                pick = Some(None);
            }
            // The shortcut that matters in practice — you are listening to a
            // repeater, it is sending its tone, and you want only that.
            if let Some(h) = heard {
                if armed != Some(h)
                    && crate::chrome::chip(ui, false, tr!("topbar-tone-use", tone = h.label()))
                        .on_hover_text(tr!("topbar-require-tone-currently-being-received"))
                        .clicked()
                {
                    pick = Some(Some(h));
                }
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            ui.label(RichText::new(tr!("topbar-ctcss")).size(10.0).color(crate::theme::CYAN_DIM()));
            egui::Grid::new("ctcss-grid").spacing([3.0, 3.0]).show(ui, |ui| {
                for (i, &tenths) in sdroxide_types::CTCSS_TONES.iter().enumerate() {
                    let t = SubTone::Ctcss(tenths);
                    if crate::chrome::chip(ui, armed == Some(t), t.label()).clicked() {
                        pick = Some(Some(t));
                    }
                    if i % 10 == 9 {
                        ui.end_row();
                    }
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("DCS").size(10.0).color(crate::theme::CYAN_DIM()));
            if crate::chrome::chip(ui, armed == Some(SubTone::Dcs), tr!("topbar-any-dcs"))
                .on_hover_text(tr!("topbar-open-any-dcs-coded-signal"))
                .clicked()
            {
                pick = Some(Some(SubTone::Dcs));
            }
        });
        if let Some(tone) = pick {
            self.state.rx[0].tone_sql = tone; // optimistic echo
            cmds.push(Command::SetToneSquelch { rx: RxId::Main, tone });
        }
    }

    /// The sub receiver's own controls, shown only while it is running. The sub
    /// has a frequency, a mode and a filter of its own — none of which the main
    /// receiver's controls can reach — so without this module it is a second
    /// receiver that can only be switched on and off.
    fn sub_rx_module(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, w: f32) {
        // Width past the design size goes to the frequency field on the top
        // row and the volume rail on the bottom one — one growing control per
        // row, so both rows widen by the same amount.
        let extra = (w - SUB_W).clamp(0.0, RAIL_STRETCH_MAX);
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                self.sub_controls(ui, cmds, false, extra);
            });
        });
    }

    /// The sockets the radio will put its receiver on, or empty where it has
    /// no selector to offer. Only worth a control where there is a choice.
    fn rig_antennas(&self) -> &[String] {
        match &self.caps {
            Some(c) if c.antennas_rx.len() > 1 => &c.antennas_rx,
            _ => &[],
        }
    }

    fn rig_antenna_label<'a>(&self, name: &'a str) -> &'a str {
        if self.state.pa_enable.is_some() {
            use sdroxide_types::HpsdrIoRxInput;
            if name == HpsdrIoRxInput::Radio.label() {
                return "ANT";
            }
            if name == HpsdrIoRxInput::IoBoard.label() {
                return "AuxRF";
            }
            if name == HpsdrIoRxInput::IoBoardPureSignal.label() {
                return "AuxRF+PS";
            }
        }
        name
    }

    fn rig_antenna_w(&self, ui: &egui::Ui) -> f32 {
        self.rig_antennas().iter().fold(0.0f32, |w, name| {
            w.max(crate::chrome::chip_width(ui, self.rig_antenna_label(name), None))
        })
    }

    /// Whether the radio's "receiving antenna" flag is really its transverter
    /// port, as on an ELAD FDM-DUO — see [`Self::xvtr_chip`].
    fn rx_ant_is_xvtr(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.rx_antenna_is_xvtr)
    }

    /// The label the extra-port chip wears on this radio.
    fn rx_ant_label(&self) -> &'static str {
        if self.rx_ant_is_xvtr() { XVTR_LABEL } else { RX_ANT_LABEL }
    }

    /// The FDM-DUO's transverter port. Lit — in the warning colour, because
    /// the PA is then out of circuit and HF has no power — while the rig sends
    /// its transmit out of the 0 dBm RF OUT SMA (`TT1`).
    ///
    /// Lighting it also moves receive to the RX-only socket, where the
    /// transverter's IF comes back, so the 5 W path is never on the
    /// transverter; putting it out returns transmit to the PA and the receiver
    /// to the socket it was on before. The engine refuses either while keyed.
    fn xvtr_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, on: bool, ants: &[String]) {
        let clicked = crate::chrome::chip_accent(
            ui,
            on,
            XVTR_LABEL,
            crate::theme::YELLOW(),
            crate::theme::INK_ON_BRIGHT(),
        )
        .on_hover_text(tr!("topbar-elad-xvtr"))
        .clicked();
        if !clicked {
            return;
        }
        // Mid-over the engine refuses the switch and says why; the receive
        // socket must not move on its own either.
        if self.state.tx.ptt || self.state.tx.tune {
            cmds.push(Command::SetRxAntenna(!on));
            return;
        }
        let rx_only = ants.iter().any(|a| a == XVTR_RX_SOCKET);
        if !on {
            if rx_only && self.state.antenna_rx != XVTR_RX_SOCKET {
                self.xvtr_prev_ant = Some(self.state.antenna_rx.clone());
                self.state.antenna_rx = XVTR_RX_SOCKET.to_string(); // optimistic echo
                cmds.push(Command::SetAntenna { dir: Direction::Rx, name: XVTR_RX_SOCKET.into() });
            }
            self.state.rx_antenna = true;
            cmds.push(Command::SetRxAntenna(true));
        } else {
            self.state.rx_antenna = false;
            cmds.push(Command::SetRxAntenna(false));
            if let Some(prev) = self.xvtr_prev_ant.take()
                && ants.contains(&prev)
            {
                self.state.antenna_rx = prev.clone();
                cmds.push(Command::SetAntenna { dir: Direction::Rx, name: prev });
            }
        }
    }

    /// Whether the radio's own power switch can be reached from here.
    fn rig_power(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.commands_rig_power)
    }

    /// Whether the radio has a separate receiving antenna to switch in and out
    /// of circuit, and which way it is set. A different thing from the socket
    /// chip beside it: this one leaves the main aerial on transmit throughout.
    fn rig_rx_antenna(&self) -> Option<bool> {
        self.caps.as_ref().filter(|c| c.has_rx_antenna).map(|_| self.state.rx_antenna)
    }

    /// The radio's built-in antenna tuner and what it last said, or `None`
    /// where it has none.
    fn rig_atu(&self) -> Option<sdroxide_types::AtuState> {
        self.caps.as_ref().filter(|c| c.has_atu).map(|_| self.state.atu)
    }

    /// Whether the tune box carries an SWR bar: on every FLEX, with a tuner or
    /// without — without one is when watching the match matters most, an
    /// external tuner being turned by hand.
    ///
    /// The FLEX alone for now: it is the radio the tune box was made for, and
    /// the one whose SWR is known to arrive whoever keyed the over. Any radio
    /// with `has_swr_sensor` could carry it.
    fn tune_box_swr(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.driver == "smartsdr" && c.has_swr_sensor)
    }

    /// Whether the tuner shares the aerial row rather than taking one of its
    /// own. The box is two rows tall, so it does exactly when the aerials and
    /// the power switch already hold both — it is an aerial-side control, so
    /// that is the row it belongs beside.
    fn atu_in_ant_row(&self) -> bool {
        self.ant_row_shown() && self.rig_power()
    }

    /// Whether the aerial row has anything on it: sockets or a receiving
    /// antenna.
    fn ant_row_shown(&self) -> bool {
        !self.rig_antennas().is_empty() || self.rig_rx_antenna().is_some()
    }

    /// Whether the RIG box has anything to carry. Like DIV and SUB, it appears
    /// only for hardware that has what it drives — a strip is too narrow to
    /// hold controls for a radio that would ignore them.
    fn rig_box_shown(&self) -> bool {
        self.ant_row_shown()
            || self.state.pa_enable.is_some()
            || self.rig_power()
            || self.rig_atu().is_some()
            || self.tune_box_swr()
    }

    /// The RIG box's natural width: the wider of its two rows.
    fn rig_rows_w(&self, ui: &egui::Ui) -> f32 {
        let gap = MODULE_ROW_SPACING;
        let body = egui::TextStyle::Body.resolve(ui.style());
        let ants = self.rig_antennas();
        // The aerial row: the label, the socket chip where there is a choice of
        // sockets, and the receiving antenna's own chip where there is one.
        // Both are optional and either may be alone — an IC-7300MK2 has one
        // socket and a receiving antenna, an IC-7700 the other way about.
        let mut top = 0.0f32;
        if !ants.is_empty() {
            // The chip wears whichever socket the radio is on, so the box has
            // to be as wide as the longest of them or it would resize as the
            // operator switched.
            top += gap + self.rig_antenna_w(ui);
        }
        if self.rig_rx_antenna().is_some() {
            top += gap + crate::chrome::chip_width(ui, self.rx_ant_label(), None);
        }
        if top > 0.0 {
            if self.state.pa_enable.is_some() {
                top -= gap;
            } else {
                top += crate::chrome::text_width(ui, "ANT", body.clone());
            }
        }
        let pa_row = if self.state.pa_enable.is_some() {
            crate::chrome::chip_width(ui, PA_LABEL, None)
        } else {
            0.0
        };
        // The tuner: its label, the tune chip at the wider of its two labels,
        // and the bypass chip — on the aerial row or on a row of its own.
        let mut atu_row = 0.0f32;
        if self.rig_atu().is_some() {
            atu_row = crate::chrome::text_width(ui, "ATU", body.clone())
                + gap
                + crate::chrome::chip_width(ui, ATU_TUNE_LABEL, None)
                    .max(crate::chrome::chip_width(ui, ATU_TUNING_LABEL, None))
                + gap
                + crate::chrome::chip_width(ui, ATU_BYPASS_LABEL, None);
            if self.atu_in_ant_row() {
                top += gap + atu_row;
                atu_row = 0.0;
            }
        }
        let bottom = if self.rig_power() {
            crate::chrome::text_width(ui, "PWR", body.clone())
                + gap
                + crate::chrome::chip_width(ui, "ON", None)
                + gap
                + crate::chrome::chip_width(ui, "OFF", None)
        } else {
            0.0
        };
        let swr_row = if self.tune_box_swr() {
            crate::chrome::text_width(ui, "SWR", body.clone())
                + gap
                + SWR_BAR_W
                + gap
                + crate::chrome::text_width(ui, SWR_READOUT_W, body)
        } else {
            0.0
        };
        top.max(bottom).max(atu_row).max(swr_row).max(pa_row) + 2.0 * crate::chrome::MODULE_MARGIN_X
    }

    /// The RIG box: the radio's aerial socket and its power switch.
    fn rig_module(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, w: f32) {
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                self.rig_controls(ui, cmds, false);
            });
        });
    }

    /// The radio's own switches — the body of the RIG box, and of the RIG
    /// menu. See [`crate::chrome::control_row`] for `narrow`.
    ///
    /// The socket is a cycling chip rather than a combo, for the same reason
    /// the AGC and DIV chips are: a combo inside a menu opens a second popup
    /// layer, and clicking it counts as "outside" and closes the menu it was
    /// opened from. Two or three sockets is hardly a walk.
    ///
    /// The power switch is two buttons rather than a toggle, because nothing
    /// here *reads* it: a radio that is off answers nothing, so the only thing
    /// a toggle could show is the last thing it was told. Same reasoning as the
    /// pair in Settings → Radio, which these do not replace.
    fn rig_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, narrow: bool) {
        let ants: Vec<String> = self.rig_antennas().to_vec();
        let rx_ant = self.rig_rx_antenna();
        // One row for the aerials, whichever of the two the radio has. It stays
        // one row on purpose: the box is two rows tall and the power switch
        // owns the other.
        if self.ant_row_shown() {
            crate::chrome::control_row(ui, narrow, |ui| {
                if self.state.pa_enable.is_none() {
                    ui.label("ANT").on_hover_text(tr!("topbar-which-socket-back-radio-receiving"));
                }
                if !ants.is_empty() {
                    let here = ants.iter().position(|a| *a == self.state.antenna_rx);
                    let label = match here {
                        Some(i) => self.rig_antenna_label(&ants[i]),
                        // Before the radio has said, and after a switch to a
                        // socket this list does not name.
                        None => "—",
                    };
                    let chip = if self.state.pa_enable.is_some() {
                        let size = egui::vec2(
                            self.rig_antenna_w(ui),
                            crate::chrome::chip_height(ui, None),
                        );
                        crate::chrome::chip_sized(ui, true, label, size)
                    } else {
                        crate::chrome::chip(ui, true, label)
                    };
                    if chip
                        .on_hover_text(&self.state.antenna_rx)
                        .on_hover_text(tr!("topbar-sockets", sockets = ants.join(", ")))
                        .clicked()
                    {
                        let next = ants[here.map_or(0, |i| (i + 1) % ants.len())].clone();
                        self.state.antenna_rx = next.clone(); // optimistic echo
                        cmds.push(Command::SetAntenna { dir: Direction::Rx, name: next });
                    }
                }
                // The separate receiving antenna, where the radio has one: a
                // toggle rather than a choice of sockets, because that is what
                // it is — an extra input switched into the receive path, with
                // the main aerial left on transmit throughout. Lit while it is
                // in circuit, like every other chip that names a state.
                if let Some(on) = rx_ant {
                    if self.rx_ant_is_xvtr() {
                        self.xvtr_chip(ui, cmds, on, &ants);
                    } else if crate::chrome::chip(ui, on, RX_ANT_LABEL)
                        .on_hover_text(tr!("topbar-radio-s-separate-receiving-antenna"))
                        .clicked()
                    {
                        self.state.rx_antenna = !on; // optimistic echo
                        cmds.push(Command::SetRxAntenna(!on));
                    }
                }
                if let Some(atu) = self.rig_atu()
                    && self.atu_in_ant_row()
                {
                    Self::atu_chips(ui, cmds, atu);
                }
            });
        }
        // The Hermes-Lite 2's PA, remembered per band like the socket above
        // it (issue #444). Lit while the PA is enabled.
        if let Some(on) = self.state.pa_enable {
            crate::chrome::control_row(ui, narrow, |ui| {
                if crate::chrome::chip(ui, on, PA_LABEL)
                    .on_hover_text(tr!("topbar-hermes-lite-pa"))
                    .clicked()
                {
                    self.state.pa_enable = Some(!on); // optimistic echo
                    cmds.push(Command::SetPa(!on));
                }
            });
        }
        if let Some(atu) = self.rig_atu()
            && !self.atu_in_ant_row()
        {
            crate::chrome::control_row(ui, narrow, |ui| Self::atu_chips(ui, cmds, atu));
        }
        // Under the tuner it reports on. A FLEX has no aerial row and no power
        // switch here, so the two of them are the box's two rows.
        if self.tune_box_swr() {
            let live = self.meters.as_ref().and_then(|m| m.tx).map(|t| t.swr.filter(|s| *s >= 1.0));
            // On the air, the reading in hand — or, between the radio keying and
            // its first reading, the last one; off the air, the last one dimmed.
            let (swr, on_air) = match live {
                Some(now) => (now.or(self.last_swr), true),
                None => (self.last_swr, false),
            };
            // The SWR guard's own limit, so the bar turns red where the guard
            // would trip. `0.0` until the engine has said, as in `TxState`.
            let limit =
                Some(self.state.tx.swr_limit).filter(|l| *l > SWR_GOOD).unwrap_or(SWR_BAR_TOP);
            crate::chrome::control_row(ui, narrow, |ui| Self::swr_bar(ui, swr, on_air, limit));
        }
        if self.rig_power() {
            crate::chrome::control_row(ui, narrow, |ui| {
                ui.label("PWR").on_hover_text(tr!("topbar-radio-s-own-power-switch"));
                if crate::chrome::chip(ui, false, "ON")
                    .on_hover_text(tr!("topbar-switch-radio"))
                    .clicked()
                {
                    cmds.push(Command::SetRigPower(true));
                }
                if crate::chrome::chip(ui, false, "OFF")
                    .on_hover_text(tr!("topbar-switch-radio-off-audio-meters"))
                    .clicked()
                {
                    cmds.push(Command::SetRigPower(false));
                }
            });
        }
    }

    /// The tune box's SWR row: a bar from 1:1 to [`SWR_BAR_TOP`] and the
    /// reading beside it, live while on the air and dimmed afterwards.
    fn swr_bar(ui: &mut egui::Ui, swr: Option<f32>, on_air: bool, limit: f32) {
        use egui::{CornerRadius, Stroke, StrokeKind};
        let hover = tr!(
            "topbar-swr-match-antenna-presents",
            good = format!("{SWR_GOOD:.1}"),
            limit = format!("{limit:.1}")
        );
        ui.label("SWR").on_hover_text(&hover);
        let h = (ui.text_style_height(&egui::TextStyle::Body) * 0.6).max(6.0);
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(SWR_BAR_W, h), egui::Sense::hover());
        resp.on_hover_text(&hover);
        let p = ui.painter();
        let r = CornerRadius::same(2);
        p.rect_filled(rect, r, crate::theme::INPUT_BG());
        if let Some(s) = swr {
            let colour = if s <= SWR_GOOD {
                crate::theme::GREEN()
            } else if s <= limit {
                crate::theme::YELLOW()
            } else {
                crate::theme::ALERT()
            };
            let colour = if on_air { colour } else { colour.gamma_multiply(0.45) };
            // Never quite empty: a perfect match is a reading too, and an empty
            // bar would read as no reading at all.
            let frac = ((s - 1.0) / (SWR_BAR_TOP - 1.0)).clamp(0.04, 1.0);
            let mut fill = rect;
            fill.set_width(rect.width() * frac);
            p.rect_filled(fill, r, colour);
        }
        p.rect_stroke(rect, r, Stroke::new(1.0, crate::theme::LINE()), StrokeKind::Inside);
        let text = swr.map_or_else(|| "—".to_string(), |s| format!("{s:.1}"));
        let ink = if on_air { crate::theme::TEXT_STRONG() } else { crate::theme::TEXT() };
        let w =
            crate::chrome::text_width(ui, SWR_READOUT_W, egui::TextStyle::Body.resolve(ui.style()));
        ui.add_sized([w, h], egui::Label::new(RichText::new(text).color(ink)))
            .on_hover_text(&hover);
    }

    /// The antenna tuner's label and its two chips.
    ///
    /// Neither chip echoes optimistically. A tune is the radio's to run and to
    /// judge — it keys its own carrier, takes as long as the match takes, and
    /// may fail — so what the chips show is only ever what it last reported.
    fn atu_chips(ui: &mut egui::Ui, cmds: &mut Vec<Command>, atu: sdroxide_types::AtuState) {
        use sdroxide_types::AtuStatus;
        let state = match atu.status {
            AtuStatus::Idle => tr!("topbar-atu-idle"),
            AtuStatus::Tuning => tr!("topbar-atu-tuning"),
            AtuStatus::Tuned if atu.using_memory => tr!("topbar-atu-tuned-from-memory"),
            AtuStatus::Tuned => tr!("topbar-atu-tuned"),
            AtuStatus::Bypass => tr!("topbar-atu-bypass"),
            AtuStatus::Failed => tr!("topbar-atu-failed"),
            AtuStatus::Aborted => tr!("topbar-atu-aborted"),
        };
        let mut hover = format!("{}", tr!("topbar-atu-built-in-tuner", state = state));
        if atu.reg7_supported {
            if let Some(reg7) = atu.reg7_status {
                let meaning = match reg7 {
                    0x00 => "Idle / operation complete",
                    0x01 => "Tune command accepted",
                    0x02 => "Bypass command accepted",
                    0x04 => "Bypass pulse active",
                    0x05 => "Tune preparation; waiting for tuner KEY",
                    0x08 => "Tune result confirmation; RF withdrawn",
                    0xEE => "Tuner requests an RF carrier",
                    0xFA => "Tune failed: AH-4 KEY input disconnected",
                    0xFB => "Tune failed: KEY did not go low within 600 ms",
                    0xFC => "Tune failed: AH-4 failure pulse detected",
                    0xFD => "Tune failed: tuner operation timed out (4 s)",
                    _ => "Unknown Reg7 status",
                };
                let freshness = if atu.reg7_fresh { "fresh" } else { "stale" };
                hover.push_str(&format!("\nReg7: 0x{reg7:02X} — {meaning} ({freshness})"));
            } else {
                hover.push_str("\nReg7: unavailable");
            }
        }
        if let Some(error) = atu.command_error {
            let message = match error {
                sdroxide_types::AtuCommandError::Rejected => {
                    "Host rejected the command before the I2C write"
                }
                sdroxide_types::AtuCommandError::DeliveryFailed => {
                    "Host could not deliver or confirm the I2C write"
                }
            };
            hover.push_str(&format!("\nCommand delivery: {message}"));
        }
        ui.label("ATU").on_hover_text(hover);
        let tuning = atu.status == AtuStatus::Tuning;
        let matched = atu.enabled && atu.status == AtuStatus::Tuned;
        let label = if tuning { ATU_TUNING_LABEL } else { ATU_TUNE_LABEL };
        if crate::chrome::chip(ui, tuning || matched, label)
            .on_hover_text(tr!("topbar-atu-start-tune"))
            .clicked()
        {
            cmds.push(Command::AtuTune);
        }
        if crate::chrome::chip(ui, !atu.enabled, ATU_BYPASS_LABEL)
            .on_hover_text(tr!("topbar-atu-bypass-hint"))
            .clicked()
        {
            cmds.push(Command::AtuBypass);
        }
    }

    /// Whether two coherent aerials are being combined into the span on
    /// screen — a LimeSDR's two chains, an RSPduo's two tuners. The source
    /// says so; nothing here has to know which board it is.
    fn has_diversity(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.diversity)
    }

    /// The filter's settings, from the radio's own configuration.
    ///
    /// Fetched here rather than waiting for the settings dialog to be opened:
    /// these controls are on the strip precisely so that nobody has to open
    /// it. One read of one small file, once, on a radio that has a filter.
    fn div_cfg(&mut self) -> Option<(DiversityMode, f32, bool)> {
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
        div_settings(self.div_source_cfg()?)
    }

    /// Whose diversity filter this radio's DIV box drives: the receiver lent
    /// to it as its panadapter, if it borrows one, else its own (#637). The
    /// borrowing radio is a CAT rig, whose own config has no filter in it, so
    /// the box never showed there.
    fn div_source_cfg(&mut self) -> Option<&sdroxide_types::RadioConfig> {
        let lender = self.radio_cfg.as_ref()?.panadapter.source_radio;
        let Some(id) = lender else { return self.radio_cfg.as_ref() };
        if self.div_lender.as_ref().map(|(i, _)| *i) != Some(id) {
            self.div_lender = self.ctrl.lender_radio_config(id).map(|c| (id, c));
        }
        self.div_lender.as_ref().map(|(_, c)| c)
    }

    /// Change the filter and remember the change.
    ///
    /// Two messages, and both are wanted: the pseudo-gain reaches the running
    /// filter now, and the configuration is what it comes back as after a
    /// reconnect. Saving without reopening is exactly what the settings
    /// dialog's own live controls do. A borrowed receiver's filter is saved
    /// to its own radio, not to this one's.
    fn div_edit(&mut self, cmds: &mut Vec<Command>, element: &str, db: f64) {
        cmds.push(Command::SetGain { dir: Direction::Rx, element: element.to_string(), db });
        // A restart is momentary — there is nothing about it to remember.
        if element == DIV_RESET_ELEMENT {
            return;
        }
        let lender = self.radio_cfg.as_ref().and_then(|c| c.panadapter.source_radio);
        let cfg = match lender {
            Some(id) => match self.div_lender.as_mut() {
                Some((i, c)) if *i == id => c,
                _ => return,
            },
            None => match self.radio_cfg.as_mut() {
                Some(c) => c,
                None => return,
            },
        };
        if !set_div_setting(cfg, element, db) {
            return;
        }
        match lender {
            Some(id) => self.ctrl.set_lender_radio_config(id, cfg.clone()),
            None => {
                cmds.push(Command::SetRadioConfig { cfg: Box::new(cfg.clone()), reopen: false })
            }
        }
    }

    /// The DIV box: the diversity filter, on the strip because it is worked
    /// while listening (issue #165).
    fn div_module(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, w: f32) {
        let extra = (w - div_rows_w(ui)).clamp(0.0, RAIL_STRETCH_MAX);
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                ui.spacing_mut().slider_width = STRIP_RAIL_W + extra;
                self.div_controls(ui, cmds, false);
            });
        });
    }

    /// The diversity filter's controls — the body of the DIV box, and of the
    /// DIV menu. See [`crate::chrome::control_row`] for `narrow`.
    ///
    /// Which way it combines, how fast it chases, and holding it: the three
    /// an operator reaches for with the waterfall in front of them. Everything
    /// else about the filter — how many taps, what the second aerial's gain
    /// is — is set once and left, and stays in Settings → Radio.
    fn div_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, narrow: bool) {
        let Some((mode, rate, frozen)) = self.div_cfg() else { return };
        crate::chrome::control_row(ui, narrow, |ui| {
            ui.label(RichText::new("DIV").size(11.0).strong());
            // A cycling chip rather than a combo, for the same reason as the
            // AGC chip: a combo inside a menu opens a second popup layer, and
            // clicking it counts as "outside" and closes the menu it was
            // opened from. Two settings is hardly a walk.
            //
            // Lit in both modes, by the AGC chip's rule: lit is a filter at
            // work, and the box exists only while one runs. Neither mode is an
            // "off", so neither may look like one; the hint names the mode
            // the chip shows and what a click turns it into.
            // Why: HDZ 2026-11-29, on the IF chip that read ZERO IF dark and
            //      then on this one, COMBINE lit and CANCEL dark: "das finde
            //      ich nicht gui konsistent"; "dann mach den anderen chip auch
            //      heile".
            let combine = mode == DiversityMode::Combine;
            if crate::chrome::chip(ui, true, DIV_MODE_LABELS[usize::from(combine)])
                .on_hover_text(if combine {
                    tr!("topbar-div-combine-hint")
                } else {
                    tr!("topbar-div-cancel-hint")
                })
                .clicked()
            {
                self.div_edit(cmds, DIV_MODE_ELEMENT, f64::from(u8::from(!combine)));
            }
            if crate::chrome::chip(ui, frozen, tr!("topbar-hold"))
                .on_hover_text(tr!("topbar-stop-filter-moving-reach-moment"))
                .clicked()
            {
                self.div_edit(cmds, DIV_FREEZE_ELEMENT, f64::from(u8::from(!frozen)));
            }
            if crate::chrome::chip(ui, false, tr!("topbar-restart"))
                .on_hover_text(tr!("topbar-zero-filter-find-null-again"))
                .clicked()
            {
                self.div_edit(cmds, DIV_RESET_ELEMENT, 1.0);
            }
        });
        crate::chrome::control_row(ui, narrow, |ui| {
            ui.label(tr!("topbar-adapt")).on_hover_text(tr!("topbar-how-fast-filter-chases-slow"));
            let mut v = rate;
            if crate::chrome::slider_wheel(
                crate::chrome::slider(ui, Slider::new(&mut v, 0.0..=1.0).show_value(false)),
                &mut v,
                0.0..=1.0,
                0.01,
            )
            .changed()
            {
                self.div_edit(cmds, DIV_RATE_ELEMENT, f64::from(v));
            }
        });
    }

    /// The sub receiver's controls — the body of the SUB box, and of the SUB
    /// menu. See [`crate::chrome::control_row`] for `narrow`; `extra` widens
    /// the frequency field and the volume rail, and the popup passes 0.
    fn sub_controls(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        narrow: bool,
        extra: f32,
    ) {
        // The sub tunes anywhere inside the device passband and nowhere outside
        // it: both receivers are DDCs on the same IQ stream.
        let half = self.state.sample_rate / 2.0;
        let (dev_lo, dev_hi) = (self.state.center_hz - half, self.state.center_hz + half);
        // Field height, and the height every row is told to be. egui sizes a
        // horizontal row from `interact_size.y` and then grows it as taller
        // widgets land in it — which drops everything added after the first
        // chip a few pixels below everything added before it. Starting the row
        // at the height its tallest widget will be leaves nothing to grow.
        // A touched layout has already raised `interact_size` to a fingertip;
        // don't shrink it back down.
        let field_h = ui.spacing().interact_size.y.max(22.0);
        ui.spacing_mut().interact_size.y = field_h;
        // Frequency, mode, and the two moves worth a single click:
        // send the sub to the dial, or bring the dial to the sub.
        crate::chrome::control_row(ui, narrow, |ui| {
            ui.label(
                RichText::new("SUB")
                    .color(crate::widgets::spectrum_view::SUB_COLOR)
                    .size(11.0)
                    .strong(),
            );
            let mut hz = self.state.sub_rx_hz;
            let resp = ui
                .add_sized(
                    [116.0 + extra, field_h],
                    DragValue::new(&mut hz)
                        .speed(10.0)
                        .range(dev_lo..=dev_hi)
                        // Typed and shown in MHz — the unit the operator
                        // reads a frequency in — while the drag step
                        // stays in Hz so it tunes like a dial.
                        .custom_formatter(|v, _| format!("{:.6}", v / 1e6))
                        .custom_parser(|s| s.trim().parse::<f64>().ok().map(|m| m * 1e6))
                        .suffix(" MHz"),
                )
                .on_hover_text(tr!("topbar-where-sub-receiver-listens-shift"));
            if resp.changed() {
                self.state.sub_rx_hz = hz; // optimistic echo
                cmds.push(Command::SetSubRxFreq(hz));
            }
            if let Some(m) = sub_mode_picker(ui, self.state.rx[1].mode, narrow) {
                cmds.push(Command::SetMode { rx: RxId::Sub, mode: m });
            }
            if crate::chrome::chip(ui, false, tr!("topbar-dial"))
                .on_hover_text(tr!("topbar-move-sub-receiver-main-dial"))
                .clicked()
            {
                cmds.push(Command::SetSubRxFreq(self.state.rx_freq_hz()));
            }
            if crate::chrome::chip(ui, false, tr!("topbar-dial-2"))
                .on_hover_text(tr!("topbar-move-main-dial-sub-receiver"))
                .clicked()
            {
                cmds.push(Command::SetVfo { vfo: self.state.active_vfo, hz: self.state.sub_rx_hz });
            }
        });
        // Filter, level, mute.
        crate::chrome::control_row(ui, narrow, |ui| {
            let rx1 = self.state.rx[1];
            let max = rx1.mode.max_filter_hz();
            ui.label(tr!("topbar-filter"))
                .on_hover_text(tr!("topbar-sub-receiver-passband-edges-hz"));
            let mut lo = rx1.filter_lo;
            let mut hi = rx1.filter_hi;
            let lo_changed = ui
                .add_sized([70.0, field_h], DragValue::new(&mut lo).speed(10).range(-max..=max))
                .changed();
            let hi_changed = ui
                .add_sized([70.0, field_h], DragValue::new(&mut hi).speed(10).range(-max..=max))
                .changed();
            if lo_changed || hi_changed {
                let (lo, hi) = if rx1.mode.filter_symmetric() {
                    // A channel about the carrier: whichever edge was typed
                    // sets the half width and the other follows (issue #256),
                    // the same rule the panadapter grips follow.
                    let half = if hi_changed { hi.abs() } else { lo.abs() }.clamp(25.0, max);
                    (-half, half)
                } else {
                    // Same 50 Hz floor the waterfall grips enforce, so the
                    // passband can't be dragged shut from either route.
                    (lo.min(hi - 50.0), hi.max(lo + 50.0))
                };
                (self.state.rx[1].filter_lo, self.state.rx[1].filter_hi) = (lo, hi);
                cmds.push(Command::SetFilter { rx: RxId::Sub, lo, hi });
            }
            let mut vol = rx1.volume;
            ui.label(tr!("topbar-vol")).on_hover_text(tr!("topbar-sub-receiver-level-plays-right"));
            if ui
                .scope(|ui| {
                    ui.spacing_mut().slider_width = 64.0 + extra;
                    crate::chrome::slider_wheel(
                        crate::chrome::slider(
                            ui,
                            Slider::new(&mut vol, 0.0..=1.0).show_value(false),
                        ),
                        &mut vol,
                        0.0..=1.0,
                        0.01,
                    )
                })
                .inner
                .changed()
            {
                self.state.rx[1].volume = vol; // optimistic echo
                cmds.push(Command::SetVolume { rx: RxId::Sub, v: vol });
            }
            if crate::chrome::chip_accent(
                ui,
                rx1.muted,
                tr!("topbar-mute"),
                crate::theme::ALERT(),
                Color32::WHITE,
            )
            .clicked()
            {
                cmds.push(Command::SetMute { rx: RxId::Sub, muted: !rx1.muted });
            }
        });
    }

    /// The PTT latching chip, red even at rest — it is the transmit control,
    /// and the one chip in the strip whose accident matters. Only the desktop
    /// draws it here: a compact layout keys the transmitter from the menu row
    /// instead, where it is one tap away rather than two — burying
    /// push-to-talk in a menu is not a thing to do to an operator.
    fn tx_ptt_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let tx = self.state.tx;
        let label = RichText::new(tr!("topbar-ptt")).size(15.0).strong();
        // Tinted only while idle: keyed, the chip fills red and the label
        // needs its white ink (`chip_enabled_tinted` is the precedent).
        let label = if tx.ptt_on() { label } else { label.color(crate::theme::ALERT()) };
        if crate::chrome::chip_accent_sized(
            ui,
            tx.ptt_on(),
            label,
            crate::theme::ALERT(),
            Color32::WHITE,
            tx_key_chip_size(ui),
        )
        .clicked()
        {
            cmds.push(Command::SetPtt(!tx.ptt));
        }
    }

    /// The TUNE latching chip: keys a carrier at the tune level drawn beside
    /// it.
    fn tx_tune_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let tx = self.state.tx;
        if crate::chrome::chip_accent_sized(
            ui,
            tx.tune && !tx.two_tone,
            RichText::new(tr!("topbar-tune")).size(15.0),
            crate::theme::YELLOW(),
            crate::theme::INK_ON_CYAN(),
            tx_key_chip_size(ui),
        )
        .clicked()
        {
            tune_clicked(tx, false, cmds);
        }
        self.tx_two_tone_chip(ui, cmds);
    }

    /// The two-tone chip beside TUNE (issue #525): one click keys the
    /// two-tone test signal at the tune level, another unkeys it — what other
    /// SDR programs call their "Tone" button. Lit only while that is what is
    /// on the air, so it and TUNE never both read as keyed.
    fn tx_two_tone_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let tx = self.state.tx;
        if crate::chrome::chip_accent(
            ui,
            tx.tune && tx.two_tone,
            RichText::new(tr!("topbar-two-tone")).size(15.0),
            crate::theme::YELLOW(),
            crate::theme::INK_ON_CYAN(),
        )
        .on_hover_text(tr!("topbar-two-tone-hover"))
        .clicked()
        {
            tune_clicked(tx, true, cmds);
        }
    }

    /// The voice keyer's chip, where the keyer can transmit — every voice mode
    /// plus RADE, which takes a message as its microphone.
    fn tx_keyer_chip(&mut self, ui: &mut egui::Ui) {
        if !self.state.rx[0].mode.allows_voice_keyer() {
            return;
        }
        // Lit while a message is on the air, so the button doubles as
        // the "something is transmitting from the keyer" indicator.
        let playing = self.voice.playing.is_some();
        let hover = match self.voice.playing {
            Some(i) => tr!(
                "topbar-voice-keyer-tx",
                slot = sdroxide_types::slot_label(i as usize, &self.voice.slot(i as usize).name)
            ),
            None => tr!("topbar-voice-keyer-record-transmit-stored").to_string(),
        };
        if crate::chrome::chip_accent(
            ui,
            playing || self.show_voice,
            RichText::new(" ▶ ").size(15.0),
            if playing { crate::theme::ALERT() } else { crate::theme::CYAN() },
            if playing { Color32::WHITE } else { crate::theme::INK_ON_CYAN() },
        )
        .on_hover_text(hover)
        .clicked()
        {
            self.show_voice = !self.show_voice;
        }
    }

    /// What Drive is worth on the band that is about to be transmitted on,
    /// including the per-band calibration standing between the slider and the
    /// transmitter.
    ///
    /// The calibration had nowhere to show itself: it is set in a settings
    /// table, applied inside the engine, and reported only to the log — so an
    /// operator who set a row and saw no difference had no way to tell a trim
    /// that was not reaching the radio from one that was reaching it and doing
    /// what it was told (issue #376). Stated in decibels and not converted into
    /// a percentage of the slider, because what a decibel of *output power* is
    /// worth in slider units depends on the radio underneath — see
    /// [`sdroxide_types::BandDriveTrim::factor_for`].
    fn drive_hover(&self) -> String {
        let hz = self.state.tx_freq_hz();
        let band = sdroxide_types::Band::containing(hz);
        let gen_band = band == sdroxide_types::Band::Gen;
        let db = self.radio_cfg.as_ref().map_or(0.0, |c| c.drive_trim_db(hz));
        let trim = match (db == 0.0, gen_band) {
            (true, true) => tr!("topbar-drive-uncal-gen"),
            (true, false) => tr!("topbar-drive-uncal-band", band = band.label()),
            (false, true) => tr!(
                "topbar-drive-cal-gen",
                trim = format!("{db:+.1}"),
                diff = format!("{:.1}", db.abs()),
                more = if db < 0.0 { "less" } else { "more" }
            ),
            (false, false) => tr!(
                "topbar-drive-cal-band",
                band = band.label(),
                trim = format!("{db:+.1}"),
                diff = format!("{:.1}", db.abs()),
                more = if db < 0.0 { "less" } else { "more" }
            ),
        };
        tr!("topbar-drive-hover", trim = trim)
    }

    /// The Drive label + rail + readout.
    ///
    /// `pad` is room left after the label, so the condensed box can start its
    /// Drive and Tune rails at the same place (0 elsewhere).
    fn tx_drive(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, pad: f32) {
        let mut drive = self.state.tx.drive;
        let hover = self.drive_hover();
        ui.label(tr!("topbar-drive")).on_hover_text(&hover);
        if pad > 0.0 {
            ui.add_space(pad);
        }
        if crate::chrome::slider_wheel(
            crate::chrome::slider_readout(
                ui,
                value_field_w(ui, "100%"),
                Slider::new(&mut drive, 0.0..=1.0)
                    .show_value(true)
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            ),
            &mut drive,
            0.0..=1.0,
            0.01,
        )
        .on_hover_text(&hover)
        .changed()
        {
            self.state.tx.drive = drive;
            cmds.push(Command::SetTxDrive(drive));
        }
    }

    /// Read the radio's settings on first use. The main TX meter needs the
    /// HPSDR detector calibration even when no settings window has been opened;
    /// the FDM-DUO power presets and AMP panel need the same persisted config.
    /// Once read it is never `None` again; on a remote client it is the replayed
    /// copy.
    pub(in crate::app) fn load_radio_cfg(&mut self) {
        if self.radio_cfg.is_none() {
            self.radio_cfg = self.ctrl.radio_config();
        }
    }

    /// Whether the TX box carries the 1W / 3W / 5W / MAX buttons: an ELAD
    /// FDM-DUO that can transmit with a Rig control (CAT) port set — over the
    /// ELAD backend with its serial port, or as a CAT rig of the ELAD family —
    /// and no other radio (AJ3G, 18 Oct 2026: "that setting should only appear
    /// for ELAD Users", and "only when ELAD TX is enabled in CAT/Rig Control").
    /// An FDM-S2 has no transmitter, so `tx_channels` is 0 and it never sees
    /// them.
    pub(in crate::app) fn duo_presets_apply(&self) -> bool {
        let Some(c) = self.caps.as_ref() else { return false };
        if c.tx_channels == 0 {
            return false;
        }
        let serial = self.radio_cfg.as_ref().is_some_and(|r| !r.cat.serial.path.is_empty());
        (c.driver == "elad" && serial)
            || (c.driver == "cat"
                && c.label == format!("{} (CAT)", sdroxide_types::CatFamily::Elad.label()))
    }

    /// Whether MIC A and DIG A are offered: the power buttons' radio, but
    /// over the ELAD backend only. The engine follows both choices for that
    /// driver alone, so on a CAT rig of the ELAD family they would do nothing.
    pub(in crate::app) fn elad_monitor_chips(&self) -> bool {
        self.duo_presets_apply() && self.caps.as_ref().is_some_and(|c| c.driver == "elad")
    }

    /// What the presets column costs beside the TX rows, its gap included; 0
    /// where it is not drawn.
    fn tx_duo_col_w(&self, ui: &egui::Ui) -> f32 {
        if !self.duo_presets_apply() {
            return 0.0;
        }
        let labels: Vec<&str> = super::duo_power::PRESETS.iter().map(|&(l, _)| l).collect();
        let caption_w = |c: &str| {
            crate::chrome::text_width(ui, &c.to_uppercase(), egui::FontId::proportional(9.5))
        };
        MODULE_ROW_SPACING + chip_row_w(ui, &labels).max(caption_w(DUO_PRESETS_CAPTION))
    }

    /// The FDM-DUO's power buttons, captioned underneath so an operator can
    /// tell they are the radio's own and not the amplifier's. Each puts the
    /// DUO's menu 34 on that setting now and saves it, so it is sent again at
    /// every connect; see [`super::duo_power`].
    ///
    /// DIG A sits under the caption, centred under 3W and 5W (AJ3G, 13 Nov
    /// 2026): [`Self::tx_dig_chip`].
    fn tx_duo_presets(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let current = self.radio_cfg.as_ref().map(|r| r.cat.elad_tx_power);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, 2.0);
            let row = ui.horizontal(|ui| {
                for &(label, code) in &super::duo_power::PRESETS {
                    let lit = current == Some(code);
                    let resp = crate::chrome::chip(ui, lit, label)
                        .on_hover_text(super::duo_power::hover(code));
                    if resp.clicked()
                        && !lit
                        && let Some(cfg) = self.radio_cfg.as_mut()
                    {
                        cfg.cat.elad_tx_power = code;
                        cmds.push(Command::SetRadioConfig {
                            cfg: Box::new(cfg.clone()),
                            reopen: false,
                        });
                        cmds.push(Command::SetRigPowerStep(code));
                    }
                }
            });
            let w = row.response.rect.width();
            // The caption straight under the buttons it names, then DIG A,
            // both centred under the row, which puts DIG A under 3W and 5W
            // (AJ3G, 13 Nov 2026: "move the ELAD FDM-DUO PWR above DIG A").
            ui.allocate_ui_with_layout(
                egui::vec2(w, 0.0),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.set_min_width(w);
                    ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, 2.0);
                    let ink = ui.visuals().widgets.inactive.fg_stroke.color;
                    ui.label(
                        RichText::new(DUO_PRESETS_CAPTION.to_uppercase())
                            .size(9.5)
                            .strong()
                            .color(ink),
                    );
                    if self.elad_monitor_chips() {
                        self.tx_dig_chip(ui, cmds);
                    }
                },
            );
        });
    }

    /// DIG A, under the TX power buttons (AJ3G, 13 Nov 2026): lit when the
    /// operator hears their own signal on an over sdroxide keyed (the digital
    /// modes, TUNE, PTT). Saved without a reopen and taken at the next
    /// key-down. Its partner for the radio's own microphone is
    /// [`RxChip::Mic`], right of REC. FDM-DUO only, like the power buttons.
    fn tx_dig_chip(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let lit = self.radio_cfg.as_ref().is_some_and(|r| r.elad.hear_own_tx);
        let resp = crate::chrome::chip(ui, lit, super::duo_power::DIGI_CHIP)
            .on_hover_text(super::duo_power::monitor_hover(1, lit));
        if resp.clicked()
            && let Some(cfg) = self.radio_cfg.as_mut()
        {
            cfg.elad.hear_own_tx = !lit;
            cmds.push(Command::SetRadioConfig { cfg: Box::new(cfg.clone()), reopen: false });
        }
    }

    /// The tune-carrier level: label + rail + readout. `pad` as for
    /// [`Self::tx_drive`].
    fn tx_tune_level(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, pad: f32) {
        let mut tune_drive = self.state.tx.tune_drive;
        ui.label(tr!("topbar-tune-2"));
        if pad > 0.0 {
            ui.add_space(pad);
        }
        if crate::chrome::slider_wheel(
            crate::chrome::slider_readout(
                ui,
                value_field_w(ui, "100%"),
                Slider::new(&mut tune_drive, 0.0..=1.0)
                    .show_value(true)
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            ),
            &mut tune_drive,
            0.0..=1.0,
            0.01,
        )
        .changed()
        {
            self.state.tx.tune_drive = tune_drive;
            cmds.push(Command::SetTuneDrive(tune_drive));
        }
    }

    /// The "Mic" caption over or beside the mic-gain rail, which is also the
    /// way into the TX Audio window — the microphone's processing belongs with
    /// the microphone's level. Drawn in the accent colour while the chain is
    /// doing something, so a processed voice never goes out unannounced.
    ///
    /// A label that takes clicks rather than a chip, so it costs the TX box
    /// exactly the width the plain caption did.
    fn tx_mic_caption(&mut self, ui: &mut egui::Ui, text: RichText) {
        let active = self.state.tx.voice.active();
        let text = if active { text.color(crate::theme::CYAN()) } else { text };
        let hover = if active {
            tr!("topbar-tx-audio-processing-microphone-click")
        } else {
            tr!("topbar-click-open-tx-audio-gate")
        };
        if ui.add(egui::Label::new(text).sense(egui::Sense::click())).on_hover_text(hover).clicked()
        {
            self.tx_audio.open = !self.tx_audio.open;
        }
    }

    /// The Mic gain: label + rail, no readout.
    fn tx_mic(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mut mic = self.state.tx.mic_gain;
        self.tx_mic_caption(ui, RichText::new(tr!("topbar-mic")));
        if crate::chrome::slider_wheel(
            crate::chrome::slider(ui, Slider::new(&mut mic, 0.0..=1.0).show_value(false)),
            &mut mic,
            0.0..=1.0,
            0.01,
        )
        .changed()
        {
            self.state.tx.mic_gain = mic;
            cmds.push(Command::SetMicGain(mic));
        }
    }

    /// Whether the envelope processor is the live control for what is on the
    /// air — and so whether either transmit surface should offer it.
    ///
    /// Two things have to hold, and each rules out a rail that would do
    /// nothing:
    ///
    /// - the mode is voice single sideband. Every digital mode carries its
    ///   information in the very envelope this processor flattens, so there is
    ///   nothing for it to do in one;
    /// - and we make that sideband ourselves. A radio that modulates the audio
    ///   we send it (a CAT rig on its sound card, a FLEX, an Icom on its
    ///   network port) builds the envelope in its own DSP, downstream of
    ///   anything this end can do to it — which is the same split
    ///   [`digi_tx_level_applies_to`] turns on, read the other way round, and
    ///   the same one the engine builds its envelope processor behind: no
    ///   modulator this end, no `Cessb` in the chain.
    ///
    /// A control that is present but inert is a control an operator will spend
    /// an evening turning up.
    fn cessb_applies(&self) -> bool {
        cessb_applies_to(self.state.rx[0].mode, self.caps.as_ref())
    }

    /// The hover that explains the envelope processor wherever it is drawn.
    fn cessb_hover(&self) -> String {
        tr!("topbar-cessb-hover", now = cessb_value_text(self.state.tx.cessb_db))
    }

    /// Controlled-envelope SSB: label + rail, in decibels of compression.
    ///
    /// A single number, because that is the control: with nothing driven into
    /// the envelope processor it cannot do anything, so "how much" already
    /// answers "whether", and there is no switch to leave in the wrong position.
    fn tx_cessb(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mut db = self.state.tx.cessb_db;
        let hover = self.cessb_hover();
        ui.label(tr!("topbar-cessb")).on_hover_text(hover.clone());
        if crate::chrome::slider_wheel(
            crate::chrome::slider_readout(
                ui,
                value_field_w(ui, "88 dB"),
                Slider::new(&mut db, 0.0..=sdroxide_types::CESSB_MAX_DB)
                    .show_value(true)
                    .custom_formatter(|v, _| cessb_value_text(v as f32)),
            ),
            &mut db,
            0.0..=sdroxide_types::CESSB_MAX_DB,
            1.0,
        )
        .on_hover_text(hover)
        .changed()
        {
            self.state.tx.cessb_db = db;
            cmds.push(Command::SetCessb(db));
        }
    }

    /// The envelope processor as a vertical rail with its name above, in the
    /// column beside the mic rail — the shape the condensed box has room for.
    ///
    /// Named rather than captioned with its own readout, unlike the
    /// transmit-audio rail it stands beside: "CESSB" is not a word anyone
    /// guesses from a number, the rail's own position already says off from
    /// on, and the figure is one hover away. The whole control costs the box
    /// [`TX_CESSB_COL_W`] of width, and only in the modes that can use it.
    fn tx_cessb_vertical(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mut db = self.state.tx.cessb_db;
        let hover = self.cessb_hover();
        let mut set = None;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(tr!("topbar-cessb")).size(10.5)).on_hover_text(hover.clone());
            // The rail takes whatever height the label left it.
            ui.spacing_mut().slider_width = (ui.available_height() - 2.0).max(24.0);
            if crate::chrome::slider_wheel(
                crate::chrome::slider_vertical(
                    ui,
                    Slider::new(&mut db, 0.0..=sdroxide_types::CESSB_MAX_DB)
                        .vertical()
                        .show_value(false),
                ),
                &mut db,
                0.0..=sdroxide_types::CESSB_MAX_DB,
                1.0,
            )
            .on_hover_text(hover)
            .changed()
            {
                set = Some(db);
            }
        });
        if let Some(db) = set {
            self.state.tx.cessb_db = db;
            cmds.push(Command::SetCessb(db));
        }
    }

    /// The Mic gain as a vertical rail with its label above — the whole
    /// control costs the condensed TX box [`TX_MIC_COL_W`] of width instead of
    /// a third slider row's worth.
    fn tx_mic_vertical(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            self.tx_mic_caption(ui, RichText::new(tr!("topbar-mic")).size(10.5));
            let mut mic = self.state.tx.mic_gain;
            // The rail takes whatever height the label left it.
            ui.spacing_mut().slider_width = (ui.available_height() - 2.0).max(24.0);
            if crate::chrome::slider_wheel(
                crate::chrome::slider_vertical(
                    ui,
                    Slider::new(&mut mic, 0.0..=1.0).vertical().show_value(false),
                ),
                &mut mic,
                0.0..=1.0,
                0.01,
            )
            .on_hover_text(tr!("topbar-microphone-gain"))
            .changed()
            {
                self.state.tx.mic_gain = mic;
                cmds.push(Command::SetMicGain(mic));
            }
        });
    }

    /// Whether the digital transmit-audio level is the live control for what is
    /// on the air — and so whether the strip should offer it (issue #186).
    ///
    /// Three things have to hold, and each rules out a rail that would do
    /// nothing:
    ///
    /// - the radio modulates what we send it (a CAT rig on its sound card, a
    ///   FLEX, an Icom on its network port). Where we modulate it ourselves the
    ///   modulator and Drive own the level and this is never consulted;
    /// - the mode transmits through the digi engine at all;
    /// - and for CW, that the rig is keyed as audio. With its own keyer sending,
    ///   CW leaves as text over the control port and never touches the card.
    ///
    /// Not gated on the mode being *digital*: RADE is, and its microphone is
    /// the payload, so it keeps the mic rail and reaches this one from the TX
    /// menu instead — see [`Self::tx_controls`].
    fn digi_tx_level_applies(&self) -> bool {
        digi_tx_level_applies_to(self.state.rx[0].mode, self.caps.as_ref())
    }

    /// The mode's transmit-audio level as the strip should draw it, in dB.
    fn digi_tx_level_db(&self) -> f32 {
        sdroxide_types::tx_level_db(self.digi_cfg_edit.tx_level_for(self.state.rx[0].mode))
    }

    /// Send a level the operator has just set, and keep the local copy in step
    /// so the rail does not snap back before the engine's echo arrives.
    ///
    /// Gated on `digi_cfg_seeded` like every other write to this configuration:
    /// before the first status the local copy is `DigiConfig::default()`, and a
    /// command built from it would be a level nobody asked for.
    fn set_digi_tx_level(&mut self, db: f32, cmds: &mut Vec<Command>) {
        if !self.digi_cfg_seeded {
            return;
        }
        let mode = self.state.rx[0].mode;
        let level = sdroxide_types::tx_level_from_db(db);
        self.digi_cfg_edit.set_tx_level(mode, level);
        cmds.push(Command::SetDigiTxLevel { mode, level });
    }

    /// The hover that explains the transmit-audio level wherever it is drawn.
    fn digi_tx_level_hover(&self) -> String {
        if self.state.rx[0].mode.is_fm_carrier() {
            tr!("topbar-deviation-how-far-mode-s")
        } else {
            tr!("topbar-transmit-audio-how-hard-mode")
        }
    }

    /// The transmit-audio level: label + rail + dB readout, laid out like Drive.
    fn tx_digi_level(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mut db = self.digi_tx_level_db();
        ui.label(tr!("topbar-tx-audio"));
        if crate::chrome::slider_wheel(
            crate::chrome::slider_readout(
                ui,
                value_field_w(ui, "-88 dB"),
                Slider::new(&mut db, sdroxide_types::TX_AUDIO_LEVEL_MIN_DB..=0.0)
                    .show_value(true)
                    .custom_formatter(|v, _| format!("{v:.0} dB")),
            ),
            &mut db,
            sdroxide_types::TX_AUDIO_LEVEL_MIN_DB..=0.0,
            1.0,
        )
        .on_hover_text(self.digi_tx_level_hover())
        .changed()
        {
            self.set_digi_tx_level(db, cmds);
        }
    }

    /// The transmit-audio level as a vertical rail, in the mic rail's place.
    ///
    /// Its caption is its readout rather than a name: the level in dB, which is
    /// the number the operator is trying to see. The control it replaces was a
    /// drag-value in a dialog most digital modes cannot even open, and being
    /// unable to see the figure is half of what issue #186 reported.
    fn tx_digi_level_vertical(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        let mut db = self.digi_tx_level_db();
        let hover = self.digi_tx_level_hover();
        let mut set = None;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(format!("{db:.0} dB")).size(10.5));
            // The rail takes whatever height the caption left it.
            ui.spacing_mut().slider_width = (ui.available_height() - 2.0).max(24.0);
            if crate::chrome::slider_wheel(
                crate::chrome::slider_vertical(
                    ui,
                    Slider::new(&mut db, sdroxide_types::TX_AUDIO_LEVEL_MIN_DB..=0.0)
                        .vertical()
                        .show_value(false),
                ),
                &mut db,
                sdroxide_types::TX_AUDIO_LEVEL_MIN_DB..=0.0,
                1.0,
            )
            .on_hover_text(hover)
            .changed()
            {
                set = Some(db);
            }
        });
        if let Some(db) = set {
            self.set_digi_tx_level(db, cmds);
        }
    }

    /// The transmit controls as the TX menu shows them: the keyer and the
    /// levels, in the order the box draws them. PTT is on the strip already;
    /// TUNE rides with the caller (see [`Self::tx_menu`]). See
    /// [`crate::chrome::control_row`] for `narrow`.
    fn tx_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, narrow: bool) {
        // Both levels where both apply, unlike the condensed box: this is a
        // list with room to grow, so there is no reason to make RADE — the one
        // mode that has a use for each — choose between them.
        //
        // Mic stays wherever the box would still be showing it, which is what
        // keeps the two surfaces saying the same thing. It is inert in a
        // digital mode whatever the radio is, but only where the level rail
        // stands in its place has anything replaced it; dropping it in the menu
        // and not in the box would just be the same control missing from one of
        // the two places it lives.
        let level = self.digi_tx_level_applies();
        let mic = self.state.rx[0].mode.allows_voice_keyer() || !level;
        crate::chrome::control_row(ui, narrow, |ui| {
            self.tx_keyer_chip(ui);
            self.tx_drive(ui, cmds, 0.0);
            if self.duo_presets_apply() {
                self.tx_duo_presets(ui, cmds);
            }
            self.tx_tune_level(ui, cmds, 0.0);
            if mic {
                self.tx_mic(ui, cmds);
            }
            if level {
                self.tx_digi_level(ui, cmds);
            }
            // The envelope processor, where it reaches the air at all — see
            // [`Self::cessb_applies`]. The condensed box draws the same
            // control as a rail beside the mic one, so neither surface is
            // missing a control the other has (issue #294).
            if self.cessb_applies() {
                self.tx_cessb(ui, cmds);
            }
        });
    }

    /// The condensed TX box's natural width — [`tx_rows_w_for`] with the
    /// voice keyer's presence read off the current mode.
    fn tx_rows_w(&self, ui: &egui::Ui) -> f32 {
        let keyer = self.state.rx[0].mode.allows_voice_keyer();
        tx_rows_w_for(ui, keyer, self.tx_side_col_w() + self.tx_duo_col_w(ui))
    }

    /// What the condensed TX box's right-hand columns cost: the transmit-audio
    /// rail where it applies, else the mic rail — exactly one of the two is
    /// drawn, so the box pays for one of them — plus the envelope rail beside
    /// it in the voice modes that can use it, gap included.
    ///
    /// In practice the second column only ever joins the mic one: the
    /// transmit-audio rail wants a radio that modulates what we send it, and
    /// CESSB wants one that does not.
    fn tx_side_col_w(&self) -> f32 {
        let side = if self.digi_tx_level_applies() { TX_LEVEL_COL_W } else { TX_MIC_COL_W };
        side + if self.cessb_applies() { MODULE_ROW_SPACING + TX_CESSB_COL_W } else { 0.0 }
    }

    /// The condensed TX box, keyed by what each row transmits: PTT beside the
    /// drive it keys at (and the voice keyer, which transmits the same way),
    /// TUNE beside the carrier level it keys at, and the levels that are not
    /// keyed at all standing at the right as vertical rails — the mic gain (or
    /// the transmit-audio level standing in for it), and the envelope
    /// processor where it applies. Each row's rail is sized so the two
    /// readouts end flush with each other at the box edge, whatever width the
    /// packer granted.
    fn tx_condensed(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, w: f32) {
        let keyer = self.state.rx[0].mode.allows_voice_keyer();
        let level = self.digi_tx_level_applies();
        let cessb = self.cessb_applies();
        let duo = self.duo_presets_apply();
        let side_w = self.tx_side_col_w() + self.tx_duo_col_w(ui);
        let (fixed1, fixed2) = tx_rows_fixed_w(ui, keyer);
        let inner = w - 2.0 * crate::chrome::MODULE_MARGIN_X - 4.0;
        let rows_w = inner - TX_MIC_GAP - side_w;
        // One rail length for both rows (AJ3G, 13 Nov 2026: the Tune slider
        // the same length as Drive's). The shorter row's label is padded, so
        // the rails start together and the readouts still end flush.
        let rail = (rows_w - fixed1.max(fixed2)).max(STRIP_RAIL_W);
        let (rail1, rail2) = (rail, rail);
        let (pad1, pad2) = ((fixed2 - fixed1).max(0.0), (fixed1 - fixed2).max(0.0));
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = rail1;
                    self.tx_ptt_chip(ui, cmds);
                    self.tx_keyer_chip(ui);
                    self.tx_drive(ui, cmds, pad1);
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = rail2;
                    self.tx_tune_chip(ui, cmds);
                    self.tx_tune_level(ui, cmds, pad2);
                });
            });
            if duo {
                self.tx_duo_presets(ui, cmds);
            }
            // The side rail stands apart from the rows' readouts, so it reads
            // as its own control rather than a fourth element of the rows.
            //
            // One of these two, never both. In a digital mode the mic gain
            // reaches nothing — the microphone is drained and discarded, and
            // only the voice paths ever scale it — so the level rail takes its
            // place rather than crowding a box of fixed height with a dead
            // control beside a live one. Flipping USB to FT8 and watching the rail change is
            // also how an operator finds this at all, which is the other half
            // of issue #186.
            ui.add_space(TX_MIC_GAP - MODULE_ROW_SPACING);
            if level {
                self.tx_digi_level_vertical(ui, cmds);
            } else {
                self.tx_mic_vertical(ui, cmds);
            }
            // And the envelope processor beside it in voice sideband, in the
            // signal's own order: the mic gain drives what CESSB then flattens.
            // Without this the control existed only in the TX menu, which the
            // desktop strip does not have — the whole of issue #294.
            if cessb {
                self.tx_cessb_vertical(ui, cmds);
            }
        });
    }

    /// The SKIM chip: lit while any skimmer runs, and a popup with one row per
    /// kind (CW / PSK / RTTY) — an on/off chip plus that skimmer's squelch, the
    /// SNR a track must reach before it earns a box on the waterfall — and the
    /// RSID chip below them. Fades out on its own like the band/mode popup.
    fn skimmer_button(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, extra: f32) {
        let [_, skim, _] = DISPLAY_TOOL_CHIPS;
        let btn = chip_stretched(ui, self.state.skimmer.any_enabled(), skim, extra)
            .on_hover_text(tr!("topbar-cw-psk-rtty-skimmers-decode"));
        let popup_id = egui::Popup::default_response_id(&btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.skimmer_popup_since);
        let resp = egui::Popup::from_toggle_button_response(&btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                crate::chrome::menu_caption(ui, &tr!("topbar-skimmers"));
                self.skimmer_controls(ui, cmds);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.skimmer_popup_since = Some(now); // keep it up while the pointer is on it
            }
        }
    }

    /// One row per skimmer kind: an on/off chip plus that skimmer's squelch.
    ///
    /// Its own function because a menu has to inline this rather than open it
    /// as a popup — a popup opened from a popup counts as a click outside the
    /// first, which closes the menu out from under the control being reached
    /// for.
    fn skimmer_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>) {
        // A CAT rig feeding demodulated audio has no IQ span to skim; the engine
        // forces the skimmers off there, so the rows are shown disabled.
        let wideband = self.caps.as_ref().is_none_or(|c| !c.audio_mode);
        {
            {
                // Edit a copy and send the whole struct on any change; the
                // engine echoes it back in the next RadioState.
                let mut cfg = self.state.skimmer;
                // A grid so the squelch fields line up under each other despite
                // the kind chips having different widths.
                egui::Grid::new("skimmer-kinds").num_columns(3).spacing([6.0, 5.0]).show(
                    ui,
                    |ui| {
                        if !wideband {
                            ui.disable();
                        }
                        for kind in SkimmerKind::ALL {
                            if crate::chrome::chip(ui, cfg.enabled(kind), kind.label())
                                .on_hover_text(tr!("topbar-run-skimmer"))
                                .clicked()
                            {
                                cfg.set_enabled(kind, !cfg.enabled(kind));
                            }
                            ui.label(
                                RichText::new(tr!("topbar-sql"))
                                    .size(10.0)
                                    .color(crate::theme::CYAN_DIM()),
                            );
                            let mut sql = cfg.squelch_db(kind);
                            if ui
                                .add(
                                    DragValue::new(&mut sql)
                                        .speed(0.25)
                                        .range(0..=40)
                                        .suffix(" dB"),
                                )
                                .on_hover_text(tr!("topbar-minimum-snr-decoded-signal-needs"))
                                .changed()
                            {
                                cfg.set_squelch_db(kind, sql);
                            }
                            ui.end_row();
                        }
                    },
                );
                // RSID has no squelch, so it is not a row of the grid.
                ui.add_space(2.0);
                ui.add_enabled_ui(wideband, |ui| {
                    if crate::chrome::chip(ui, cfg.rsid, SkimmerKind::Rsid.label())
                        .on_hover_text(tr!("topbar-run-rsid"))
                        .clicked()
                    {
                        cfg.rsid = !cfg.rsid;
                    }
                });
                if !wideband {
                    ui.label(
                        RichText::new(tr!("topbar-needs-wideband-iq-source"))
                            .size(9.5)
                            .color(crate::theme::gray(150)),
                    );
                }

                // Which decoder reads the CW, and — for the neural one, the only
                // one whose cost depends on it — how many stations at once.
                if wideband && cfg.enabled(SkimmerKind::Cw) {
                    ui.add_space(2.0);
                    crate::chrome::menu_caption(ui, &tr!("topbar-cw-decoder"));
                    ui.horizontal_wrapped(|ui| {
                        for d in CwEngine::ALL {
                            if crate::chrome::chip(ui, cfg.cw_decoder == d, d.tr())
                                .on_hover_text(d.hint())
                                .clicked()
                            {
                                cfg.cw_decoder = d;
                            }
                        }
                    });
                    if cfg.cw_decoder == CwEngine::Neural {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(tr!("topbar-stations"))
                                    .size(10.0)
                                    .color(crate::theme::CYAN_DIM()),
                            );
                            for n in sdroxide_types::CW_SLOT_CHOICES {
                                if crate::chrome::chip(ui, cfg.cw_slots == n, &n.to_string())
                                    .on_hover_text(tr!("topbar-how-many-signals-model-reads"))
                                    .clicked()
                                {
                                    cfg.cw_slots = n;
                                }
                            }
                        });
                    }
                }

                ui.add_space(2.0);
                crate::chrome::menu_caption(ui, &tr!("topbar-spots"));
                crate::app::panels::save_text_chip(
                    ui,
                    !self.skimmer_spots.is_empty(),
                    "sdroxide-skimmer.txt",
                    &tr!("topbar-save-skimmer-s-spot-list"),
                    || crate::app::save_text::skimmer_text(&self.skimmer_spots),
                );

                if cfg != self.state.skimmer {
                    cmds.push(Command::SetSkimmerConfig(cfg));
                }
            }
        }
    }

    /// The solar view and the chips that pick what the panadapter draws — the
    /// condensed Display box's top row, and the head of the DISP menu's row.
    /// `extra` stretches each chip past its label; the popup passes 0, which
    /// draws exactly the chip it always drew.
    ///
    /// `narrow` marks the menu, which cannot open SPEC's popup — a popup
    /// opened from a popup counts as a click outside the first and closes it,
    /// exactly as for SKIM and FFT below — so the menu leaves the chip out here
    /// and [`Self::display_controls`] inlines its contents instead.
    fn display_view_chips(&mut self, ui: &mut egui::Ui, narrow: bool, extra: f32) {
        let [fft, spec, fit, wide] = DISPLAY_VIEW_CHIPS;
        // Only a front end with a full-band lane has ever sent one of these, so
        // its presence is what says the strip is on offer at all — there is no
        // capability flag for it, and inventing one would mean a wire-format
        // change for something the frames themselves already answer.
        let has_wide = self.wide_frame.is_some();
        // A phone draws the waterfall alone, so the two chips that choose what
        // else is drawn have nothing to control there.
        let picks_layers = !crate::layout::tier(ui.ctx()).waterfall_only();
        // FFT and SPEC side by side, the waterfall's and the spectrum's
        // popups; a menu inlines both below instead.
        // Why: HDZ 2026-11-09: "Knöpfe SPEC und FIT tauschen, weil FFT und
        //      SPEC gehören zusammen".
        if !narrow {
            self.fft_button(ui, fft, extra);
        }
        if picks_layers && !narrow {
            self.layers_button(ui, spec, extra);
        }
        // FIT, the switch that keeps the floor and ceiling set by itself.
        // Lit while the floor/ceiling are kept fitted by themselves. Switching
        // it on fits immediately, which is also how a one-off fit is asked for:
        // click it off and on again.
        if chip_stretched(ui, self.view.auto_fit, fit, extra)
            .on_hover_text(tr!("topbar-keep-floor-ceiling-set-best"))
            .clicked()
        {
            self.view.auto_fit = !self.view.auto_fit;
            if self.view.auto_fit {
                self.fit_levels_now(ui.input(|i| i.time));
            }
        }
        if picks_layers
            && has_wide
            && chip_stretched(ui, self.view.wide_waterfall, wide, extra)
                .on_hover_text(tr!("topbar-show-hide-full-band-waterfall"))
                .clicked()
        {
            self.view.wide_waterfall = !self.view.wide_waterfall;
            // History kept while the strip is hidden would come back as a
            // block of minutes-old band, drawn as if it were the last few
            // seconds. Start it again from now instead.
            self.wide_wf.clear();
            // A loaded recording goes with it: the strip comes back live.
            #[cfg(not(target_arch = "wasm32"))]
            self.rec_tab.forget_view();
        }
    }

    /// The SPEC chip: the spectrum's controls, behind a popup. Lit while the
    /// spectrum is drawn; the waterfall's controls and light are the FFT chip's.
    fn layers_button(&mut self, ui: &mut egui::Ui, label: &str, extra: f32) {
        // Lit while the spectrum is drawn: the chip is the spectrum's, the
        // waterfall has its own behind FFT.
        // Why: HDZ 2026-11-11: "wenn ich WF anzeigen da klicke, wird der Knopf
        //      SPEC hell, brrrr".
        let shown = self.view.spectrum_visible();
        let btn = chip_stretched(ui, shown, label, extra)
            .on_hover_text(tr!("topbar-spectrum-waterfall-either-layer-both"));
        let popup_id = egui::Popup::default_response_id(&btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), popup_id, now, &mut self.layers_popup_since);
        let resp = egui::Popup::from_toggle_button_response(&btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                self.panadapter_controls(ui, false);
            });
        if let Some(r) = &resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.layers_popup_since = Some(now); // keep it up while the pointer is on it
            }
        }
    }

    /// The SPEC popup's body, and what the DISP menu inlines in its place:
    /// everything the panadapter is drawn by, in two boxes — one for the
    /// spectrum line across the top, one for the waterfall under it — so each
    /// setting sits with the half of the picture it changes.
    ///
    /// The two switches are labelled SHOW … rather than named after their
    /// layer: lit-means-drawn only reads as a switch once you already know
    /// what the chip does, and one of the four displays they reach — both off,
    /// no panadapter at all — is not a place to arrive at by guessing.
    /// Reaching it deliberately stays allowed, and is not a state to be talked
    /// out of: a mode with an operating panel gives it the whole height, and
    /// this popup is the way back.
    ///
    /// The detail and the two speeds are this screen's own preferences rather
    /// than the radio's ([`sdroxide_types::UiSettings`]), which is why they are
    /// written and persisted here instead of going out as a [`Command`].
    /// Everything that reads them picks them up again next frame, the engine's
    /// spectrum config among it.
    ///
    /// Its own function because the DISP menu has to inline it rather than
    /// open it as a popup, for the reason given on [`Self::skimmer_controls`].
    fn panadapter_controls(&mut self, ui: &mut egui::Ui, in_menu: bool) {
        // The spectrum's controls only; the waterfall's are behind FFT
        // ([`Self::spectrum_controls`]). A phone draws the waterfall alone:
        // there is no spectrum line to switch on, to peak-hold, or to slow
        // down, so this box is left out there.
        let picks_layers = !crate::layout::tier(ui.ctx()).waterfall_only();
        let w = panadapter_group_w(ui, in_menu);
        let mut cfg = self.ui_settings;
        if picks_layers {
            crate::chrome::menu_group(ui, &tr!("topbar-spectrum"), w, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let on = self.view.spectrum_visible();
                    if crate::chrome::chip(ui, on, tr!("topbar-show-spectrum"))
                        .on_hover_text(tr!("topbar-draw-spectrum-line-across-top"))
                        .clicked()
                    {
                        self.view.set_spectrum_visible(!on);
                    }
                    if crate::chrome::chip(ui, self.view.peak_hold, tr!("topbar-peak-hold"))
                        .on_hover_text(tr!("topbar-trace-highest-level-each-column"))
                        .clicked()
                    {
                        self.view.peak_hold = !self.view.peak_hold;
                    }
                    // The S/N guide: the band accumulated into one mean and drawn
                    // as S/N along the strip's bottom edge, where faint steady
                    // carriers stand out once the noise has averaged flat.
                    // Why: HDZ 2026-11-07: "als Guide im gleichen Grün"; then
                    //      "braucht kein Toggle mehr, nur unten anzeigen" — on and
                    //      off, at the bottom, where it covers least of the line.
                    if crate::chrome::chip(ui, self.view.snr_guide, tr!("topbar-snr-guide"))
                        .on_hover_text(tr!("topbar-snr-guide-tip"))
                        .clicked()
                    {
                        self.view.snr_guide = !self.view.snr_guide;
                    }
                    // Its kurtosis line, from the same mean, on or off on its
                    // own.
                    if crate::chrome::chip(ui, self.view.sk_guide, tr!("topbar-sk-guide"))
                        .on_hover_text(tr!("topbar-sk-guide-tip"))
                        .clicked()
                    {
                        self.view.sk_guide = !self.view.sk_guide;
                    }
                });
                // How tall the S/N line draws: the S/N at its full height, on a
                // rail under the chip that switches it, live while it runs.
                // Why: HDZ 2026-11-08: "zu SPEC S/N oben einen Schieberegler
                //      ran, der die Toppinggrenze des S/N-Spektrums eingrenzt in
                //      der Höhe, Default wie derzeit min = 12 dB, max = 30 dB".
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("topbar-caption-snr-top"))
                            .size(10.0)
                            .color(crate::theme::CYAN_DIM()),
                    );
                    ui.add_enabled(
                        self.view.snr_guide,
                        Slider::new(
                            &mut self.view.snr_guide_top_db,
                            crate::view::SNR_GUIDE_TOP_RANGE,
                        )
                        .step_by(1.0)
                        .show_value(true)
                        .custom_formatter(|v, _| format!("{v:.0} dB")),
                    )
                    .on_hover_text(tr!("topbar-snr-top-tip"))
                    .on_disabled_hover_text(tr!("topbar-snr-top-tip"));
                });
                // The SK line's range and how long its peaks hold, live while
                // it runs.
                // Why: HDZ 2026-11-08: "im Settings-Menü, wo auch S/N mit
                //      Schieberegler gesetzt wird, den Wertebereich des SK
                //      wählbar machen … nicht langlebig genug".
                let sk_on = self.view.sk_guide;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("topbar-caption-sk-top"))
                            .size(10.0)
                            .color(crate::theme::CYAN_DIM()),
                    );
                    ui.add_enabled(
                        sk_on,
                        Slider::new(
                            &mut self.view.sk_guide_top_db,
                            crate::view::SK_GUIDE_TOP_RANGE,
                        )
                        .step_by(1.0)
                        .show_value(true)
                        .custom_formatter(|v, _| format!("{v:.0} dB")),
                    )
                    .on_hover_text(tr!("topbar-sk-top-tip"))
                    .on_disabled_hover_text(tr!("topbar-sk-top-tip"));
                });
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("topbar-caption-sk-tau"))
                            .size(10.0)
                            .color(crate::theme::CYAN_DIM()),
                    );
                    ui.add_enabled(
                        sk_on,
                        Slider::new(&mut self.view.sk_tau_s, crate::view::SK_TAU_RANGE)
                            .logarithmic(true)
                            .show_value(true)
                            .custom_formatter(|v, _| {
                                if v < 10.0 { format!("{v:.1} s") } else { format!("{v:.0} s") }
                            }),
                    )
                    .on_hover_text(tr!("topbar-sk-tau-tip"))
                    .on_disabled_hover_text(tr!("topbar-sk-tau-tip"));
                });
                self.spectrum_3d_rows(ui);
                self.spectrum_3d_flow_row(ui, &mut cfg);
                speed_row(
                    ui,
                    &tr!("topbar-caption-reaction"),
                    &mut cfg.spectrum_speed,
                    &Speed::ALL,
                    &tr!("topbar-how-quickly-spectrum-line-follows"),
                );
            });
        }
        if cfg != self.ui_settings {
            self.ui_settings = cfg;
            crate::app::persist::persist_ui_settings(&self.ui_settings);
        }
    }

    /// The 3D row of [`Self::panadapter_controls`]: the 3D chip, and how the
    /// surface is drawn beside it, live only once the chip is lit (the flow
    /// rate under it is [`Self::spectrum_3d_flow_row`]).
    ///
    /// Greyed rather than hidden while the flat line is showing, the way the
    /// detail row greys a width this machine cannot hold: rows that come and go
    /// resize the popup under the pointer, and the choices they hold are still
    /// real ones — they are what the 3D chip will show when it is clicked.
    fn spectrum_3d_rows(&mut self, ui: &mut egui::Ui) {
        let on = self.view.spectrum_3d;
        let grey = tr!("topbar-switch-3d-set");
        // 3D heads its own row, LINES and SOLID beside it: the chip that
        // switches the surface on and the two ways it is drawn belong together.
        // Why: HDZ 2026-11-11: "der 3D-Knopf hängt da falsch rum, mach das zum
        //      Thema (3D), und daneben Linien, Voll in einer Reihe, das gehört
        //      zusammen, das Wort Fläche entfällt".
        ui.horizontal_wrapped(|ui| {
            if crate::chrome::chip(ui, on, "3D")
                .on_hover_text(format!(
                    "{}\n{}",
                    tr!("topbar-draw-spectrum-receding-surface-instead"),
                    tr!("topbar-how-3d-spectrum-drawn-only")
                ))
                .clicked()
            {
                self.view.spectrum_3d = !self.view.spectrum_3d;
            }
            for (solid, label, hint) in [
                (false, tr!("topbar-lines"), tr!("topbar-one-trace-per-remembered-spectrum")),
                (true, tr!("topbar-solid"), tr!("topbar-filled-surface-coloured-waterfall-s")),
            ] {
                let r = crate::chrome::chip_enabled(
                    ui,
                    on,
                    self.view.spectrum_3d_solid == solid,
                    &label,
                );
                if on {
                    if r.on_hover_text(hint).clicked() {
                        self.view.spectrum_3d_solid = solid;
                    }
                } else {
                    r.on_disabled_hover_text(&grey);
                }
            }
        });
    }

    /// How fast the 3D surface flows away from the viewer, under the 3D row.
    /// Live only while 3D is on.
    fn spectrum_3d_flow_row(&mut self, ui: &mut egui::Ui, cfg: &mut sdroxide_types::UiSettings) {
        let on = self.view.spectrum_3d;
        let grey = tr!("topbar-switch-3d-set");
        // The flow rate, and what each step of it means on the surface: the
        // depth is a fixed number of rows, so the rate *is* the seconds of band
        // the picture holds, and that is the number worth putting on the hover
        // rather than the rows a second nobody counts.
        let depth = crate::widgets::spectrum3d::DEPTH as f32;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(tr!("topbar-caption-flow"))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
            )
            .on_hover_text(tr!("topbar-how-fast-3d-spectrum-flows"));
            for step in Speed::SURFACE {
                let label = step.tr().to_uppercase();
                let r = crate::chrome::chip_enabled(ui, on, cfg.spectrum_3d_speed == step, &label);
                if !on {
                    r.on_disabled_hover_text(&grey);
                    continue;
                }
                let rate = sdroxide_types::UiSettings { spectrum_3d_speed: step, ..*cfg }
                    .spectrum_3d_rows_per_sec();
                let hint = tr!(
                    "topbar-waterfall-rate",
                    rows = format!("{:.0}", rate),
                    seconds = format!("{:.0}", depth / rate)
                );
                if r.on_hover_text(hint).clicked() {
                    cfg.spectrum_3d_speed = step;
                }
            }
        });
    }

    /// The detail row of [`Self::panadapter_controls`]: how many columns the
    /// panadapter is asked for, and the width that choice actually comes out at
    /// on this machine.
    ///
    /// A step this renderer cannot hold is drawn greyed with its reason on the
    /// hover rather than left out. A ladder with rungs missing reads as a bug;
    /// a ladder with rungs out of reach reads as the truth.
    fn detail_row(&self, ui: &mut egui::Ui, cfg: &mut sdroxide_types::UiSettings) {
        let report = self.detail_report(cfg.spectrum_detail);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(tr!("topbar-caption-detail"))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
            )
            .on_hover_text(tr!("topbar-how-many-columns-panadapter-waterfall"));
            for d in SpectrumDetail::ALL {
                let over = d.columns().is_some_and(|c| c > report.ceiling);
                let r = crate::chrome::chip_enabled(
                    ui,
                    !over,
                    cfg.spectrum_detail == d,
                    &detail_chip_label(d),
                );
                if over {
                    r.on_disabled_hover_text(&report.reason);
                } else {
                    let hint = match d.columns() {
                        None => tr!("topbar-read-machine-screen-take-most").to_string(),
                        Some(c) => tr!("topbar-detail-auto-columns", n = c),
                    };
                    if r.on_hover_text(hint).clicked() {
                        cfg.spectrum_detail = d;
                    }
                }
            }
            ui.label(
                RichText::new(tr!("topbar-n-columns", n = report.chosen))
                    .size(10.0)
                    .color(Color32::from_gray(150)),
            )
            .on_hover_text(tr!("topbar-width-force-right-now-whatever"));
        });
    }

    /// The level fit, the skimmers and the FFT popup — the condensed Display
    /// box's bottom row, and the tail of the DISP menu's row.
    fn display_tool_chips(
        &mut self,
        ui: &mut egui::Ui,
        cmds: &mut Vec<Command>,
        narrow: bool,
        extra: f32,
    ) {
        let [ctr, _, _] = DISPLAY_TOOL_CHIPS;
        // FIT's twin for the frequency axis (issue #174): lit while the window
        // follows the dial, so the tuned frequency stays in the middle of the
        // picture and the band scrolls past it instead of the picture jumping a
        // whole span every time the dial leaves it. Switching it on centres at
        // once, which is also how a one-off "put me back in the middle" is
        // asked for: click it on, and off again if you would rather pan freely.
        if chip_stretched(ui, self.view.center_on_vfo, ctr, extra)
            .on_hover_text(tr!("topbar-keep-tuned-frequency-middle-panadapter"))
            .clicked()
        {
            self.view.center_on_vfo = !self.view.center_on_vfo;
        }
        // In a box the skimmers hang off a chip of their own; a menu inlines
        // them below instead: a popup opened from a popup counts as a click
        // outside the first and closes it. ISM is a plain chip, so it stays.
        if !narrow {
            self.skimmer_button(ui, cmds, extra);
        }
        self.ism_chip(ui, extra);
    }

    /// The FFT chip and its popup: the waterfall's controls, lit while the
    /// waterfall is drawn. First in the Display box's top row, beside SPEC.
    fn fft_button(&mut self, ui: &mut egui::Ui, fft: &str, extra: f32) {
        // The waterfall's controls live in a popup off this button, lit while
        // the waterfall is drawn.
        let fft_btn = chip_stretched(ui, self.view.waterfall_visible(), fft, extra)
            .on_hover_text(tr!("topbar-spectrum-floor-ceiling-fft-size"));
        let fft_id = egui::Popup::default_response_id(&fft_btn);
        let now = ui.input(|i| i.time);
        let alpha =
            crate::chrome::popup_fade_alpha(ui.ctx(), fft_id, now, &mut self.fft_popup_since);
        let fft_resp = egui::Popup::from_toggle_button_response(&fft_btn)
            .frame(crate::chrome::window_frame_alpha(alpha))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_opacity(alpha);
                crate::chrome::window_body_bg(ui);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                self.spectrum_controls(ui, false);
            });
        if let Some(r) = &fft_resp {
            crate::chrome::paint_popup_cut_border(ui.ctx(), &r.response, alpha);
            if r.response.contains_pointer() {
                self.fft_popup_since = Some(now);
            }
        }
    }

    /// The ISM chip, in the Display box beside SKIM: lit, as SKIM is, while
    /// the decoder runs — it spends downconverters and a worker thread whether
    /// or not its window is open — and while the window is open.
    fn ism_chip(&mut self, ui: &mut egui::Ui, extra: f32) {
        let [_, _, ism] = DISPLAY_TOOL_CHIPS;
        let ism_running = self.state.ism.any_enabled();
        if chip_stretched(ui, ism_running || self.show_ism, ism, extra)
            .on_hover_text(if ism_running {
                // Which is not the same as "this window is open", and the chip
                // cannot say so on its own: an operator who closes the window
                // and finds the chip still lit has no way to guess that it is
                // the decoder rather than the window, or where its switch went.
                tr!("topbar-ism-band-devices-decoding-now")
            } else {
                tr!("topbar-ism-band-devices-weather-sensors")
            })
            .clicked()
        {
            self.show_ism = !self.show_ism;
        }
    }

    /// The display controls — the body of the DISP menu. See
    /// [`crate::chrome::control_row`] for `narrow`.
    fn display_controls(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, narrow: bool) {
        crate::chrome::control_row(ui, narrow, |ui| {
            self.display_view_chips(ui, narrow, 0.0);
            self.display_tool_chips(ui, cmds, narrow, 0.0);
        });
        if narrow {
            // Unconditional, unlike the SPEC chip above, which a phone leaves
            // out: the panadapter box holds more than the layer switches it is
            // the only home for, and it hides the switches itself where there
            // are no layers to pick.
            self.panadapter_controls(ui, true);
            crate::chrome::menu_caption(ui, &tr!("topbar-skimmers"));
            self.skimmer_controls(ui, cmds);
            self.spectrum_controls(ui, true);
        }
    }

    /// The condensed Display box's natural width: the wider of its two chip
    /// rows plus the box margins.
    fn display_rows_w(&self, ui: &egui::Ui) -> f32 {
        let row1: &[&str] =
            if self.wide_frame.is_some() { &DISPLAY_VIEW_CHIPS } else { &DISPLAY_VIEW_CHIPS[..3] };
        chip_row_w(ui, row1).max(chip_row_w(ui, &DISPLAY_TOOL_CHIPS))
            + 2.0 * crate::chrome::MODULE_MARGIN_X
    }

    /// The condensed Display box: the view chips on top, the tool chips below,
    /// each row's chips splitting its share of the packer's stretch evenly.
    fn display_condensed(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<Command>, w: f32) {
        let inner = w - 2.0 * crate::chrome::MODULE_MARGIN_X;
        let row1: &[&str] =
            if self.wide_frame.is_some() { &DISPLAY_VIEW_CHIPS } else { &DISPLAY_VIEW_CHIPS[..3] };
        let extra1 = ((inner - chip_row_w(ui, row1)) / row1.len() as f32).max(0.0);
        let extra2 = ((inner - chip_row_w(ui, &DISPLAY_TOOL_CHIPS))
            / DISPLAY_TOOL_CHIPS.len() as f32)
            .max(0.0);
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                ui.horizontal(|ui| self.display_view_chips(ui, false, extra1));
                ui.horizontal(|ui| self.display_tool_chips(ui, cmds, false, extra2));
            });
        });
    }

    /// Everything the waterfall is: whether it shows and which way it runs,
    /// how fast it scrolls, its contrast (floor/ceiling, which FIT sets), the
    /// labels on it, and the resolution under it (FFT size, columns). Behind
    /// the FFT chip, which stays FFT; inlined by the DISP menu — see
    /// [`Self::skimmer_controls`] for why a menu cannot use the popup.
    // Why: HDZ 2026-11-11: "ich hätte gerne eine Separation of Concerns: eins
    //      für Spectrum und eins für den Wasserfall … wenn man nicht will, dass
    //      das Label FFT verschwindet, würde ich alles, was Wasserfall ist,
    //      darunter bündeln".
    fn spectrum_controls(&mut self, ui: &mut egui::Ui, in_menu: bool) {
        let picks_layers = !crate::layout::tier(ui.ctx()).waterfall_only();
        let w = panadapter_group_w(ui, in_menu);
        let mut cfg = self.ui_settings;
        crate::chrome::menu_group(ui, &tr!("topbar-waterfall"), w, |ui| {
            ui.horizontal_wrapped(|ui| {
                if picks_layers {
                    let on = self.view.waterfall_visible();
                    if crate::chrome::chip(ui, on, tr!("topbar-show-waterfall"))
                        .on_hover_text(tr!("topbar-draw-scrolling-waterfall-below-spectrum"))
                        .clicked()
                    {
                        self.view.set_waterfall_visible(!on);
                    }
                }
                if crate::chrome::chip(ui, self.view.waterfall_flip, tr!("topbar-flip"))
                    .on_hover_text(tr!("topbar-scroll-waterfall-upwards-newest-row"))
                    .clicked()
                {
                    self.view.waterfall_flip = !self.view.waterfall_flip;
                }
            });
            speed_row_words_or_numbers(
                ui,
                &mut cfg.waterfall_speed,
                &Speed::WATERFALL,
                &tr!("topbar-how-fast-waterfall-scrolls-lines"),
            );
            // One label column for every rail of the group — τ, dim, FLOOR,
            // CEIL and S/N MIN — as wide as its widest label, so the rails
            // start and end together.
            // Why: HDZ 2026-11-07: "mach bitte bei allen FFT-Einstellungen die
            //      Regler gleich lang"; 2026-11-12: "tau, dim, boden, decke alle
            //      gleich lang, und unten s/n min auch gleiche Länge des
            //      Reglers, immer schön symmetrisch".
            let font = egui::TextStyle::Body.resolve(ui.style());
            let rail_label_w = [
                tr!("topbar-floor"),
                tr!("topbar-ceil"),
                "τ".to_string(),
                "dim".to_string(),
                tr!("topbar-caption-snr-min"),
            ]
            .iter()
            .map(|t| crate::chrome::text_width(ui, t.trim(), font.clone()))
            .fold(0.0, f32::max);
            // How the waterfall is drawn, three ways named after their
            // methods.
            // PEAK: the original, the strongest bin per column; lit while
            // neither of the other two is on.
            // WELCH: mean power instead of peak, averaged over time and
            // neighbouring bins — calmer noise, the same signals; a CW dot
            // shorter than a row or a carrier narrower than a column comes out
            // lower than with the peak.
            // REASSIGN: the reassigned spectrogram (Auger & Flandrin 1995), a
            // carrier or a tone drawn as a line on its own frequency instead
            // of the window's lobe. One or the other with WELCH: WELCH's
            // neighbour averaging would smear the lines REASSIGN draws.
            // Why: HDZ 2026-11-06: "dann nenne die Engine einfach Welch";
            //      2026-11-07: "baue in den normalen Wasserfall das
            //      HTS-Spektrum als Alternative ein neben Welch"; "Peak als Name
            //      ist gut, Interpolieren ist just a toggle".
            // Why: HDZ 2026-11-12: "baue gleich welch und reassign ein" — into
            //      the FFT popup that #844 made the waterfall's own.
            ui.horizontal_wrapped(|ui| {
                let peak = !self.view.waterfall_average && !self.view.waterfall_reassign;
                if crate::chrome::chip(ui, peak, "PEAK")
                    .on_hover_text(tr!("topbar-waterfall-peak"))
                    .clicked()
                {
                    self.view.waterfall_average = false;
                    self.view.waterfall_reassign = false;
                }
                if crate::chrome::chip(ui, self.view.waterfall_average, "WELCH")
                    .on_hover_text(tr!("topbar-waterfall-mean-not-peak"))
                    .clicked()
                {
                    self.view.waterfall_average = !self.view.waterfall_average;
                    // Switched on, WELCH starts from its default, as REASSIGN
                    // does from its own: τ 0.1 s.
                    // Why: HDZ 2026-11-12: "lass uns erst mal die defaults
                    //      anbieten. welch und reassign tau 0.1 sek, dim 10 db".
                    if self.view.waterfall_average {
                        self.view.welch_tc = crate::view::WELCH_TC_DEFAULT;
                        self.view.waterfall_reassign = false;
                    }
                }
                if crate::chrome::chip(ui, self.view.waterfall_reassign, "REASSIGN")
                    .on_hover_text(tr!("topbar-waterfall-reassign"))
                    .clicked()
                {
                    self.view.waterfall_reassign = !self.view.waterfall_reassign;
                    // Switched on, REASSIGN starts from its own settings: the
                    // rail is shared with WELCH, whose longer time would blur
                    // the lines.
                    if self.view.waterfall_reassign {
                        self.view.waterfall_average = false;
                        self.view.welch_tc = crate::view::REASSIGN_TC_DEFAULT;
                        self.view.reassign_dim_db = crate::view::REASSIGN_DIM_DEFAULT;
                    }
                }
            });
            // What the levels are measured at: the converter, or the antenna.
            ui.horizontal_wrapped(|ui| {
                let on = self.view.antenna_scale;
                if crate::chrome::chip(ui, !on, "dBFS")
                    .on_hover_text(tr!("topbar-level-scale-dbfs"))
                    .clicked()
                {
                    self.view.antenna_scale = false;
                }
                let known = self.frame.as_ref().is_some_and(|f| f.antenna_ref_db.is_some());
                if crate::chrome::chip_enabled(ui, known, on, &tr!("topbar-level-scale-dbm-chip"))
                    .on_hover_text(tr!("topbar-level-scale-dbm"))
                    .on_disabled_hover_text(tr!("topbar-level-scale-dbm-unknown"))
                    .clicked()
                {
                    self.view.antenna_scale = true;
                }
            });
            // How long WELCH averages, for the waterfall and the trace alike;
            // zero is WELCH off, anything above it on, so the chip and the rail
            // never disagree. Under REASSIGN the rail is its time average
            // alone: zero takes each row as it comes and leaves REASSIGN on.
            // Why: HDZ 2026-11-06: "die Zeitkonstante als Regler in die FFT
            //      legen und in 0,1-s-Schritten"; 2026-11-07: "tau bei Welch
            //      und Reassign max Value auf 1,0, weiter ist zu glatt".
            let reassign = self.view.waterfall_reassign;
            let tc = if self.view.waterfall_average || reassign { self.view.welch_tc } else { 0.0 };
            let mut tc = tc.min(crate::view::WELCH_TC_MAX);
            if wf_rail(
                ui,
                rail_label_w,
                "τ",
                (&mut tc, 0.0..=crate::view::WELCH_TC_MAX, 0.1),
                |v| if v <= 0.0 { "off".to_string() } else { format!("{v:.1} s") },
                tr!("topbar-welch-time-constant"),
                |_| {},
            )
            .changed()
            {
                if reassign {
                    self.view.welch_tc = tc;
                } else {
                    self.view.waterfall_average = tc > 0.0;
                    if tc > 0.0 {
                        self.view.welch_tc = tc;
                    }
                }
            }
            // REASSIGN's setting of its own, shown while it is on: how much
            // the cells left in place are darkened. Line width and gate (10 dB
            // over the median) are fixed.
            // Why: HDZ 2026-11-07: "dim wirkt subtil, also würde ich einen
            //      Wertebereich zwischen 0 und 20 dB sehen".
            if reassign {
                wf_rail(
                    ui,
                    rail_label_w,
                    "dim",
                    (&mut self.view.reassign_dim_db, 0.0..=20.0, 1.0),
                    |v| format!("{v:.0} dB"),
                    tr!("topbar-reassign-dim"),
                    |_| {},
                );
            }
            // Rails, not spinners. These are the two controls an operator moving
            // between band segments touches constantly, and a number box has to be
            // dragged by the digit or typed into — so the picture arrived at the
            // level it was left at and had to be re-fitted by hand every time
            // (issue #375). A slider is one grab from either stop, and the FIT chip
            // above sets both at once from what is on screen.
            // Through a copy, because a level set by hand goes through
            // `set_levels_by_hand`: with FIT on it becomes FIT's shift, so FIT
            // stays on and aims where the hand left it (#642, HDZ 2026-11-12).
            // The rails always show the level in force; the shift FIT carries
            // stands beside them.
            // The floor as drawn: the engine moves it with the resolution (see
            // `floor_shift_db`), and the rail follows as if moved by hand.
            let moved = self.floor_shift_db(ui.input(|i| i.time));
            let (mut floor, mut ceil) = (self.view.db_floor + moved, self.view.db_ceil);
            let (fit_on, shift) = (self.view.auto_fit, self.view.fit_shift());
            let (unit, floor_min) = (self.view.level_unit(), self.view.floor_min());
            let db = |v: f64| format!("{v:.0} {unit}");
            if wf_rail(
                ui,
                rail_label_w,
                tr!("topbar-floor").trim(),
                (&mut floor, floor_min..=-40.0, 1.0),
                db,
                tr!("topbar-level-drawn-bottom-spectrum-darkest"),
                |ui| fit_shift_readout(ui, fit_on, shift.0),
            )
            .changed()
            {
                self.view.set_levels_by_hand(floor - moved, self.view.db_ceil);
            }
            if wf_rail(
                ui,
                rail_label_w,
                tr!("topbar-ceil").trim(),
                (&mut ceil, -100.0..=20.0, 1.0),
                db,
                tr!("topbar-level-drawn-top-bring-down"),
                |ui| fit_shift_readout(ui, fit_on, shift.1),
            )
            .changed()
            {
                self.view.set_levels_by_hand(self.view.db_floor, ceil);
            }
            // One row: LABELS and LABELS BY S/N; the S/N MIN rail on the next.
            // PEAK (2 dB) and FLANKS run whenever BY S/N does, with no switches
            // of their own.
            // Why: HDZ 2026-11-11: "räume den Dialog auf … dann nächste Reihe
            //      mit dem S/N-Schieberegler"; 2026-12-02: "vereinfach mal den
            //      Labels-Chip, zu viele Optionen — lass nur mit/ohne S/N übrig
            //      und den Schieberegler".
            ui.horizontal_wrapped(|ui| {
                // LABELS: the master switch. Off, no label at all — spots and
                // decoded calls — and the switches that refine them grey out;
                // which kinds are shown stays the SPOTS window's choice.
                // Why: HDZ 2026-11-07 / 11-11: "gab es nirgendwo einen Schalter,
                //      Labels überhaupt auszuschalten?"; "Labels als eigener
                //      Knopf, wenn aus, dann alles aus".
                if crate::chrome::chip(ui, self.view.spot_labels, tr!("topbar-spot-labels-chip"))
                    .on_hover_text(tr!("topbar-spot-labels"))
                    .clicked()
                {
                    self.view.spot_labels = !self.view.spot_labels;
                }
                // Labels by S/N: a spot keeps its label only where the S/N mean
                // sees a signal. On its own switch: the mean runs for it whether
                // the S/N line shows or not.
                if crate::chrome::chip_enabled(
                    ui,
                    self.view.spot_labels,
                    self.view.snr_label_filter,
                    &tr!("topbar-snr-label-filter"),
                )
                .on_hover_text(tr!("topbar-snr-label-filter-tip"))
                .clicked()
                {
                    self.view.snr_label_filter = !self.view.snr_label_filter;
                    // Rebuild the candidates now rather than at the next minute.
                    self.broadcast_minute = -1;
                }
            });
            // The S/N threshold for labels and candidates, on a rail under
            // LABELS BY S/N, live while the guide runs.
            // Why: HDZ 2026-11-07: "S/N mit 6 ist viel zu streng, Shannon hat
            //      hier 2 … du kannst unter SPEC einen Schieberegler machen
            //      für S/N, dann habe ich das in der Hand, mit Default 2 und
            //      Range von 0..6"; then "der Regler mit S/N Minimum gehört nach
            //      unten, wo die Labels mit S/N geholt werden".
            ui.add_enabled_ui(self.view.spot_labels, |ui| {
                wf_rail(
                    ui,
                    rail_label_w,
                    tr!("topbar-caption-snr-min").trim(),
                    (&mut self.view.snr_label_min_db, crate::view::SNR_LABEL_MIN_RANGE, 0.5),
                    |v| format!("{v:.1} dB"),
                    tr!("topbar-snr-min-tip"),
                    |_| {},
                )
                .on_disabled_hover_text(tr!("topbar-snr-min-tip"));
            });
            if crate::chrome::chip_enabled(
                ui,
                self.view.spot_labels,
                self.view.decode_labels,
                &tr!("topbar-decode-labels"),
            )
            .on_hover_text(tr!("topbar-mark-every-decoded-station-waterfall"))
            .clicked()
            {
                self.view.decode_labels = !self.view.decode_labels;
            }
        });
        crate::chrome::menu_group(ui, &tr!("topbar-resolution"), w, |ui| {
            // Chips rather than a ComboBox: the combo opens a second popup
            // layer, and clicking it counts as "outside" and closes this one.
            crate::chrome::menu_caption(ui, &tr!("topbar-fft-size"));
            ui.horizontal_wrapped(|ui| {
                let cols = self.panadapter_bins();
                for n in [2048u32, 4096, 8192, 16384, 32768, 65536, 131_072] {
                    // Past the panadapter's own width a bigger transform stops
                    // adding columns and starts sharpening the ones there are —
                    // each is the maximum of more bins, so a weak carrier stands
                    // further out of the noise. Worth saying, because "no more
                    // detail" is what it looks like otherwise.
                    let hint = if n <= cols {
                        tr!("topbar-fft-bins-whole", n = n)
                    } else {
                        tr!("topbar-fft-bins-pooled", n = n, cols = cols)
                    };
                    if crate::chrome::chip(ui, self.view.fft_size == n, format!("{n}"))
                        .on_hover_text(hint)
                        .clicked()
                    {
                        self.view.fft_size = n;
                    }
                }
                // The UI tab's "Interpolate", beside the FFT sizes: how the
                // columns and rows reach the screen's pixels when their count
                // is not the screen's — the same question the FFT size and the
                // columns ask. The same setting, not a copy: the frame hands a
                // change to the UI tab and to the other radio tabs.
                // Why: HDZ 2026-11-07: "den Schalter doppeln und synchen";
                //      2026-11-12: "interpolieren unten bei Auflösung, FFT-Größe
                //      daneben ist Platz, weil interpolieren ist doch ein
                //      Auflösungsthema".
                ui.separator();
                if crate::chrome::chip(
                    ui,
                    cfg.waterfall_smooth,
                    tr!("settings-ui-smoothing-interpolate").to_uppercase(),
                )
                .on_hover_text(tr!("settings-ui-smoothing-interpolate", "hint"))
                .clicked()
                {
                    cfg.waterfall_smooth = !cfg.waterfall_smooth;
                }
            });
            self.detail_row(ui, &mut cfg);
        });
        if cfg != self.ui_settings {
            self.ui_settings = cfg;
            crate::app::persist::persist_ui_settings(&self.ui_settings);
        }
    }

    /// The first five window chips — the condensed System box's top row.
    /// `extra` stretches each chip past its label; the popup passes 0.
    fn system_chips_top(&mut self, ui: &mut egui::Ui, extra: f32) {
        let [log, spots, awards, bands, sat_label, public_sdrs] = system_chip_labels_top();
        if chip_stretched(ui, self.show_logbook, &log, extra)
            .on_hover_text(tr!("topbar-logbook-all-qsos-digital-manual"))
            .clicked()
        {
            self.show_logbook = !self.show_logbook;
        }
        if chip_stretched(ui, self.show_spots, &spots, extra)
            .on_hover_text(tr!("topbar-live-spots-dx-cluster-pota"))
            .clicked()
        {
            self.show_spots = !self.show_spots;
        }
        if chip_stretched(ui, self.show_awards, &awards, extra)
            .on_hover_text(tr!("topbar-award-tracking-dxcc-was-waz"))
            .clicked()
        {
            self.show_awards = !self.show_awards;
        }
        if chip_stretched(ui, self.show_bands, &bands, extra)
            .on_hover_text(tr!("topbar-band-conditions-published-forecast-beside"))
            .clicked()
        {
            self.show_bands = !self.show_bands;
        }
        // Accented while a satellite lock *or* the QO-100 beacon hunt is
        // running, like the scanner: both spend the receiver whether or not the
        // window is open, and that has to be visible. QO-100 shares this chip
        // because it shares the window — it is a satellite, and the only reason
        // it ever had a chip of its own was that its calibration arrived first.
        let qo100_running = self.state.qo100.enabled;
        let sat_chip = if self.sat_track.is_some() || qo100_running {
            accent_chip_stretched(
                ui,
                true,
                &sat_label,
                crate::theme::GREEN(),
                crate::theme::INK_ON_BRIGHT(),
                extra,
            )
        } else {
            chip_stretched(ui, self.show_sat, &sat_label, extra)
        };
        if sat_chip
            .on_hover_text(match (&self.sat_track, qo100_running) {
                (Some(t), _) => tr!("topbar-sat-locked", name = t.name.to_string()),
                (None, true) => tr!("topbar-satellite-qo-100-beacon-calibration"),
                (None, false) => {
                    tr!("topbar-satellite-doppler-tracking-qo-100")
                }
            })
            .clicked()
        {
            self.show_sat = !self.show_sat;
        }
        // Named for what it lists rather than for the WebSDR network, which is
        // the one thing it does *not* list: PA3FWM's receivers speak a
        // proprietary codec their author asks third-party clients to stay away
        // from, and OpenWebRX has neither a stable protocol across its forks
        // nor a machine-readable directory. "WEB SDR" on the chip had operators
        // looking for websdr.org's list behind it (issue #254).
        if chip_stretched(ui, self.show_public_sdrs, &public_sdrs, extra)
            .on_hover_text(tr!("topbar-public-sdrs-internet-browse-kiwisdr"))
            .clicked()
        {
            self.show_public_sdrs = !self.show_public_sdrs;
        }
    }

    /// The remaining window chips — the condensed System box's bottom row.
    fn system_chips_bottom(&mut self, ui: &mut egui::Ui, extra: f32, _cmds: &mut Vec<Command>) {
        let [mail, mem, scan_label, _solar, grid_label, amp_label, settings, help] =
            system_chip_labels_bottom_amp();
        let has_amp = self.has_amp();
        if chip_stretched(ui, self.mail.open, &mail, extra)
            .on_hover_text(tr!("topbar-winlink-radio-email"))
            .clicked()
        {
            self.mail.open = !self.mail.open;
        }
        if chip_stretched(ui, self.show_memories, &mem, extra)
            .on_hover_text(tr!("topbar-memory-channels"))
            .clicked()
        {
            self.show_memories = !self.show_memories;
        }
        // Accented while a scan is actually running, so its state is visible
        // with the window closed — which is how it will usually be.
        let scan = self.state.scan;
        let scan_chip = if scan.running {
            accent_chip_stretched(
                ui,
                true,
                &scan_label,
                if scan.holding { crate::theme::GREEN() } else { crate::theme::CYAN() },
                crate::theme::INK_ON_BRIGHT(),
                extra,
            )
        } else {
            chip_stretched(ui, self.show_scanner, &scan_label, extra)
        };
        if scan_chip
            .on_hover_text(if scan.holding {
                tr!("topbar-scanner-stopped-signal")
            } else if scan.running {
                tr!("topbar-scanner-running")
            } else {
                tr!("topbar-scan-memory-channels-frequency-range")
            })
            .clicked()
        {
            self.show_scanner = !self.show_scanner;
        }
        // The solar view, where HFDL stood: a window chip among the window
        // chips. HFDL went to the Display box beside SKIM.
        // Why: HDZ 2026-11-08: "der HFDL würde ich mit dem Knopf SOLAR
        //      tauschen, da der HFDL wie der SKIM-Knopf eine Betriebsanzeige ist".
        self.solar_button(ui, extra);
        // Grid tracker: the worked squares on a map, with a HEARD layer for
        // what is on the air now.
        if chip_stretched(ui, self.show_grid, &grid_label, extra)
            .on_hover_text(tr!("topbar-grid-tracker-worked-maidenhead-squares"))
            .clicked()
        {
            self.show_grid = !self.show_grid;
        }
        if has_amp {
            // Lit while the amplifier is answering and in line, so a glance says
            // whether the next over goes out at 500 W or barefoot, in the colour
            // of its worst reading; also lit, in that colour, whenever a reading
            // is past green; red while an enabled amplifier is not answering.
            let amp = &self.amp_status;
            let worst = super::amp::amp_worst(amp);
            let amp_live = amp.connected && amp.readings.is_some_and(|r| r.ptt);
            let amp_chip = if let Some(w) = worst.filter(|&w| amp_live || w > AmpLevel::Green) {
                let fill = match w {
                    AmpLevel::Green => crate::theme::GREEN(),
                    AmpLevel::Yellow => crate::theme::YELLOW(),
                    AmpLevel::Red => crate::theme::ALERT(),
                };
                accent_chip_stretched(
                    ui,
                    true,
                    &amp_label,
                    fill,
                    crate::theme::INK_ON_BRIGHT(),
                    extra,
                )
            } else if amp.configured && !amp.connected && amp.error.is_some() {
                accent_chip_stretched(
                    ui,
                    true,
                    &amp_label,
                    crate::theme::ALERT(),
                    crate::theme::INK_ON_BRIGHT(),
                    extra,
                )
            } else {
                chip_stretched(ui, self.show_amp, &amp_label, extra)
            };
            if amp_chip
                .on_hover_text(if !amp.configured {
                    tr!("topbar-amplifier-set-up-hardrock-under").to_string()
                } else if amp_live {
                    tr!("topbar-amp-in-line", model = amp.model.tr())
                } else if amp.connected {
                    tr!("topbar-amp-bypassed", model = amp.model.tr())
                } else {
                    tr!("topbar-amp-not-answering", model = amp.model.tr())
                })
                .clicked()
            {
                self.show_amp = !self.show_amp;
            }
        }
        if chip_stretched(ui, self.show_settings, &settings, extra)
            .on_hover_text(tr!("topbar-settings-device-gains-antennas-audio"))
            .clicked()
        {
            self.show_settings = !self.show_settings;
        }
        // The module windows, only while something is out of this window: a
        // click brings every module window home, a right-click opens the list
        // (which is also on `Ctrl+Alt+W`).
        if self.module_windows_chip_wanted() {
            let resp = chip_stretched(ui, self.show_windows, MODULE_WINDOWS_CHIP, extra)
                .on_hover_text(tr!("topbar-windows-chip-hint"));
            if resp.clicked() {
                self.set_all_detached(false);
                self.panel_floating = false;
            } else if resp.secondary_clicked() {
                self.show_windows = !self.show_windows;
            }
        }
        if chip_stretched(ui, self.help.open, &help, extra)
            .on_hover_text(tr!("topbar-user-manual-f1"))
            .clicked()
        {
            self.help.open = !self.help.open;
        }
    }

    /// Whether the station has an amplifier set up, and so an AMP chip.
    fn has_amp(&self) -> bool {
        self.amp_status.configured
    }

    /// The window buttons — the body of the SYS menu. See
    /// [`crate::chrome::control_row`] for `narrow`.
    fn windows_controls(&mut self, ui: &mut egui::Ui, narrow: bool, cmds: &mut Vec<Command>) {
        crate::chrome::control_row(ui, narrow, |ui| {
            self.system_chips_top(ui, 0.0);
            self.system_chips_bottom(ui, 0.0, cmds);
        });
    }

    /// The condensed System box: the window chips over two rows, each row's
    /// chips splitting its share of the packer's stretch evenly.
    fn windows_condensed(&mut self, ui: &mut egui::Ui, w: f32, cmds: &mut Vec<Command>) {
        let inner = w - 2.0 * crate::chrome::MODULE_MARGIN_X;
        let (top, bottom) = (
            system_chip_labels_top(),
            system_chips_bottom_row(self.has_amp(), self.module_windows_chip_wanted()),
        );
        let (top, bottom) = (&top[..], &bottom[..]);
        let extra1 = ((inner - chip_row_w(ui, top)) / top.len() as f32).max(0.0);
        let extra2 = ((inner - chip_row_w(ui, bottom)) / bottom.len() as f32).max(0.0);
        crate::chrome::module_bare_h(ui, w, crate::chrome::MODULE_TALL_H, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                ui.horizontal(|ui| self.system_chips_top(ui, extra1));
                ui.horizontal(|ui| self.system_chips_bottom(ui, extra2, cmds));
            });
        });
    }
}

/// What the compact layout's PTT chip is doing between frames.
///
/// Push-to-talk and a latch on one control, told apart by what the operator
/// did with it rather than by the tier the window is wearing — see
/// [`SdroxideApp::held_ptt`] for why the tier is the wrong thing to ask.
/// The state is here rather than in a pair of bools so that the one rule that
/// matters — a finger's release always unkeys — is a single `match` arm
/// somebody can check, and so [`Self::on_pointer`] can be tested without an
/// egui context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::app) enum PttPress {
    /// Nothing on the chip and nothing on the air.
    #[default]
    Idle,
    /// Pressed, and keying for as long as it stays pressed. `touch` is whether
    /// a finger started it, captured at the press because a release has no
    /// touches left to report.
    Keying { touch: bool },
    /// Left keyed by a mouse click; the next press lets go.
    Latched,
    /// The press that is letting go of a latch. Its release owes no command —
    /// without this state it would read as the end of an over that had already
    /// ended, and unkey a transmitter somebody had keyed again in between.
    Unlatching,
}

impl PttPress {
    /// Whether a pointer is on the chip right now. This is what an incoming
    /// pointer state is compared against to find an edge, so a latch — held
    /// with nothing pressing it — has to read as *not* pressed.
    pub(in crate::app) fn pressed(self) -> bool {
        matches!(self, Self::Keying { .. } | Self::Unlatching)
    }

    /// Whether the chip is holding the transmitter keyed, pressed or latched.
    /// Read where an over has to be ended by something other than the chip
    /// itself — closing the window, for one.
    pub(in crate::app) fn keying(self) -> bool {
        matches!(self, Self::Keying { .. } | Self::Latched)
    }

    /// Whether the chip counts as pressed this frame: egui's own flag for it,
    /// `down_on`, with one gap patched from the pointer button itself.
    ///
    /// A still finger held past egui's click window is read as the
    /// press-and-hold that opens a context menu, and egui implements that by
    /// taking the press off the widget — from here indistinguishable from the
    /// finger having lifted. So hold-to-talk on a touch screen cut every over
    /// at 0.8 s, and it cut them silently: a finger that jitters more than the
    /// drag threshold is a drag instead and holds fine, so the same gesture
    /// works or does not depending on how steady a hand is on it.
    ///
    /// The button is not part of that gesture, so while this chip already owns
    /// a press it is the honest answer. `pressed()` is what keeps it honest in
    /// the other direction: this can only ever *extend* a press the chip
    /// started, never begin one from a pointer that went down somewhere else.
    pub(in crate::app) fn still_down(self, down_on: bool, primary_down: bool) -> bool {
        down_on || (self.pressed() && primary_down)
    }

    /// The next state and the PTT command it owes, from one pointer edge.
    ///
    /// `down` is the new pointer state, `touch` whether a finger caused a
    /// press (meaningless on a release, and ignored there), and `click`
    /// whether egui called this release a click — short enough and still on
    /// the chip. A drag off the chip is deliberately not a click, so pressing
    /// it by accident and sliding away ends the over rather than latching it.
    pub(in crate::app) fn on_pointer(
        self,
        down: bool,
        touch: bool,
        click: bool,
    ) -> (Self, Option<bool>) {
        match (self, down) {
            // A press on a latched chip is the operator taking it back off.
            (Self::Latched, true) => (Self::Unlatching, Some(false)),
            (_, true) => (Self::Keying { touch }, Some(true)),
            // A mouse click stays on the air; a finger, and a press held too
            // long or dragged away to count as a click, does not.
            (Self::Keying { touch: false }, false) if click => (Self::Latched, None),
            (Self::Keying { .. }, false) => (Self::Idle, Some(false)),
            // The release of an unlatching press, or a stray edge.
            (_, false) => (Self::Idle, None),
        }
    }
}

/// The System box's chips, a row at a time, in the order they are drawn.
///
/// **One array per row, and `system_chips_top` / `system_chips_bottom`
/// destructure their own exhaustively** — no `..` — so a chip added to a row
/// without a label added here does not compile. That is what keeps the width
/// reservation honest, and it has to be structural rather than a comment: a box
/// reserved narrower than its contents does not clip them. The row simply
/// carries on past the box, and whatever crosses the window edge is lost. That
/// is how SCAN, SETTINGS and HELP came to vanish on the layouts where the strip
/// put this box near the end of a row — and, later, how the public-SDR chip
/// did, drawn in the top row while a single split index still counted it in the
/// bottom one.
fn system_chip_labels_top() -> [String; 6] {
    [
        tr!("topbar-chip-log"),
        tr!("topbar-chip-spots"),
        tr!("topbar-chip-awards"),
        tr!("topbar-chip-bands"),
        tr!("topbar-chip-sat"),
        tr!("topbar-chip-public-sdr"),
    ]
}

/// The rest of them, with the amplifier's chip. See [`system_chip_labels_top`].
fn system_chip_labels_bottom_amp() -> [String; 8] {
    [
        tr!("topbar-chip-mail"),
        tr!("topbar-chip-mem"),
        tr!("topbar-chip-scan"),
        SOLAR_CHIP.to_string(),
        tr!("topbar-chip-grid"),
        tr!("topbar-chip-amp"),
        tr!("topbar-chip-settings"),
        tr!("topbar-chip-help"),
    ]
}

/// The System box's bottom row as it is drawn for this station: the
/// amplifier's chip only where there is one. The strip is packed to the
/// pixel, and a chip nobody can use is width taken from every station without
/// an amplifier.
///
/// `windows` adds the **▣** module-windows chip before HELP — only while a module
/// is out of this window, so the ordinary arrangement pays no width for it (see
/// [`SdroxideApp::module_windows_chip_wanted`]).
fn system_chips_bottom_row(has_amp: bool, windows: bool) -> Vec<String> {
    let [mail, mem, scan, solar, grid, amp, settings, help] = system_chip_labels_bottom_amp();
    let mut row = if has_amp {
        vec![mail, mem, scan, solar, grid, amp, settings]
    } else {
        vec![mail, mem, scan, solar, grid, settings]
    };
    if windows {
        row.push(MODULE_WINDOWS_CHIP.to_string());
    }
    row.push(help);
    row
}

/// The module-windows chip's face: a drawn-looking square that every face this
/// program ships carries.
const MODULE_WINDOWS_CHIP: &str = "▣";

/// The Display box's top row: the FFT popup and SPEC beside it (the
/// waterfall's and the spectrum's settings), the level fit, then the full-band
/// lane, only on a front end that has one. Everything on it changes the
/// picture.
// Why: HDZ 2026-11-07: "tausche FFT mit SOLAR, dann sind oben wenigstens nur
//      optische Sachen"; 2026-11-09: "Knöpfe SPEC und FIT tauschen, weil FFT
//      und SPEC gehören zusammen".
pub(in crate::app) const DISPLAY_VIEW_CHIPS: [&str; 4] = ["FFT", "SPEC", "FIT", "WIDE"];

/// The Display box's bottom row: centre tuning and the two decoders that run
/// in the background, the skimmers and ISM, each lit while it runs.
pub(in crate::app) const DISPLAY_TOOL_CHIPS: [&str; 3] = ["CTR", "SKIM", "ISM"];

/// The solar view's chip, in the System box among the window chips since HFDL
/// took its place in the Display box. SOLAR, not "☀ 3D": "3D" is also the
/// spectrum's receding surface in SPEC.
pub(in crate::app) const SOLAR_CHIP: &str = "SOLAR";

/// The caption under the FDM-DUO's power presets (AJ3G, 18 Oct 2026).
const DUO_PRESETS_CAPTION: &str = "ELAD FDM-DUO TX PWR";

/// What a click on TUNE (`two_tone` false) or on the two-tone chip (`true`)
/// sends. Clicking the one that is lit unkeys; clicking the other keys with
/// that waveform — switching over without unkeying if TUNE was already down,
/// since the waveform is all that differs.
fn tune_clicked(tx: sdroxide_types::TxState, two_tone: bool, cmds: &mut Vec<Command>) {
    if tx.tune && tx.two_tone == two_tone {
        cmds.push(Command::SetTune(false));
    } else {
        cmds.push(Command::SetTuneTwoTone(two_tone));
        cmds.push(Command::SetTune(true));
    }
}

/// The keying chips' shared size: PTT and TUNE drawn to the wider of the two
/// labels, so the chips match and the level blocks beside them start on the
/// same column.
fn tx_key_chip_size(ui: &egui::Ui) -> egui::Vec2 {
    let w = crate::chrome::chip_width(ui, &tr!("topbar-ptt"), Some(15.0))
        .max(crate::chrome::chip_width(ui, &tr!("topbar-tune"), Some(15.0)));
    egui::vec2(w, crate::chrome::chip_height(ui, Some(15.0)))
}

/// The fixed parts of the condensed TX box's two rows — everything but the
/// slider rail: (PTT, [keyer], the Drive label and its readout) and (TUNE,
/// the Tune label and its readout), gaps included. Free functions of the
/// keyer flag, like [`plan_short_strip`], so
/// `the_condensed_tx_box_fits_its_rows` can price both states without an app.
fn tx_rows_fixed_w(ui: &egui::Ui, keyer: bool) -> (f32, f32) {
    let g = MODULE_ROW_SPACING;
    let key_w = tx_key_chip_size(ui).x;
    let label =
        |s: &str| crate::chrome::text_width(ui, s, egui::TextStyle::Body.resolve(ui.style()));
    let keyer_w = if keyer { crate::chrome::chip_width(ui, " ▶ ", Some(15.0)) + g } else { 0.0 };
    let row1 = key_w + g + keyer_w + label(&tr!("topbar-drive")) + g + g + TX_SLIDER_VALUE_W;
    let two_tone_w = crate::chrome::chip_width(ui, &tr!("topbar-two-tone"), Some(15.0)) + g;
    let row2 = key_w + g + two_tone_w + label(&tr!("topbar-tune-2")) + g + g + TX_SLIDER_VALUE_W;
    (row1, row2)
}

/// The condensed TX box's natural width: the wider of its rows' fixed parts
/// plus a rail at [`STRIP_RAIL_W`], the side column and its padding, the box
/// margins, and a few points of rounding slack.
///
/// `side_col_w` is [`TX_MIC_COL_W`] or [`TX_LEVEL_COL_W`] — exactly one of the
/// two rails is drawn, and they are not the same width.
/// [`SdroxideApp::digi_tx_level_applies`] over the two things that decide it, so
/// the rule can be tested without an application around it.
fn digi_tx_level_applies_to(mode: Mode, caps: Option<&sdroxide_types::DeviceCaps>) -> bool {
    let Some(caps) = caps else { return false };
    if !(caps.audio_mode || caps.tx_audio) || !mode.takes_digi_tx_audio() {
        return false;
    }
    mode != Mode::Cw || caps.cw_audio_keyed
}

/// [`SdroxideApp::cessb_applies`] over the two things that decide it, so the
/// rule can be tested without an application around it.
fn cessb_applies_to(mode: Mode, caps: Option<&sdroxide_types::DeviceCaps>) -> bool {
    let Some(caps) = caps else { return false };
    matches!(mode, Mode::Usb | Mode::Lsb) && !caps.audio_mode && !caps.tx_audio
}

/// The envelope processor's setting as every one of its surfaces spells it:
/// decibels of compression, and "off" at the bottom of the rail rather than
/// "0 dB", which reads like an amount.
fn cessb_value_text(db: f32) -> String {
    if db < 0.05 { tr!("topbar-off") } else { format!("{db:.0} dB") }
}

/// Whether the radio has I/Q for the REC popup to write: every source but a
/// demod-audio one, the same test the engine makes before it opens the file.
/// The sample rate says nothing about it — a sound card, an HPSDR or a Flex
/// hands over real I/Q at 24…96 kHz — and is only a guess while no radio has
/// said what it is.
fn records_iq(caps: Option<&sdroxide_types::DeviceCaps>, sample_rate: f64) -> bool {
    caps.map_or(sample_rate > 96_000.0, |c| !c.audio_mode)
}

/// The running I/Q capture's caption: size so far, and elapsed time derived
/// from it (there is no separate clock — `mb` is all this has to go on).
///
/// The minutes and seconds *must* come from the same truncated whole-second
/// count. An earlier version computed them independently — `secs / 60.0`
/// formatted with `{:.0}`, which *rounds* to the nearest minute, alongside
/// `secs as u64 % 60`, which truncates — so the minute digit jumped up a
/// full minute early, at :30 into the true minute, then the seconds went on
/// counting from a number that no longer matched it (e.g. true 2:56 shown as
/// 3:56, the exact glitch reported live: "the minute notification changes at
/// :30, not at the top of the minute"). Both fields below come from one
/// `total` now, so they can't disagree.
fn iq_recording_caption(mb: u32, rate_hz: f64) -> String {
    let total = (f64::from(mb) * f64::from(1u32 << 20) / (rate_hz.max(1.0) * 8.0)) as u64;
    format!("{mb} MB · {}:{:02}", total / 60, total % 60)
}

/// The auto-stop deadline's decision for one frame: `(deadline to keep, whether
/// the MP3 recording should stop now)`.
///
/// `stop_at` is Unix UTC seconds. A deadline is dropped as soon as the
/// recording is no longer running, so a stop that arrives from the operator's
/// chip or anywhere else never double-fires the recorder, and an armed stop
/// cannot leak into the recording that comes after the one it was set for.
fn rec_timer_tick(now: i64, stop_at: Option<i64>, recording: bool) -> (Option<i64>, bool) {
    let Some(at) = stop_at else { return (None, false) };
    if !recording {
        return (None, false);
    }
    if now >= at { (None, true) } else { (Some(at), false) }
}

/// The label for a quick-clip span: seconds under a minute, whole minutes at
/// and above it, so "30 s" and "1 min" read as what they are.
fn clip_label(secs: u16) -> String {
    if secs < 60 { format!("{secs} s") } else { format!("{} min", secs / 60) }
}

/// How long a requested clip start is waited for before it is judged failed,
/// so a recorder that will not come up is not left waiting on a span that
/// never begins.
const REC_CLIP_START_TIMEOUT_S: i64 = 3;

/// A Unix second and the span, in seconds, it belongs to: a clip request's
/// `(asked_at, secs)`, or an armed deadline's `(stop_at, secs)`.
type RecSpan = (i64, u16);

/// Arm a quick clip's deadline once its recording is actually running.
///
/// A clip pressed while idle sends `SetRecording(true)` and remembers the
/// request here as `ask = (asked_at, secs)`. The deadline cannot be armed at
/// the press because [`rec_timer_tick`] drops any deadline whose recording is
/// not running, so an early one would be cleared on the next frame before the
/// recorder came up. Instead the request waits: the first frame the recording
/// is seen running the deadline is armed, measured from that frame so the
/// clip is a full span, and the request is cleared. A start that never takes —
/// the recorder refused, or something else owns it — is dropped after
/// [`REC_CLIP_START_TIMEOUT_S`] rather than waited on forever.
///
/// Returns the request to carry and, when the recording has come up, the
/// `(stop_at, secs)` deadline to arm.
fn rec_clip_tick(
    now: i64,
    ask: Option<RecSpan>,
    recording: bool,
) -> (Option<RecSpan>, Option<RecSpan>) {
    let Some((asked_at, secs)) = ask else { return (None, None) };
    if recording {
        return (None, Some((now + i64::from(secs), secs)));
    }
    if now - asked_at >= REC_CLIP_START_TIMEOUT_S {
        return (None, None);
    }
    (Some((asked_at, secs)), None)
}

/// Whether picking `secs` on the Auto-record row clears a running "stop after"
/// deadline or a quick clip.
///
/// Arming the gate is choosing one of the two answers to when a recording ends,
/// so it takes the other one out of force. Turning the row **off** is not
/// arming the other — it is choosing neither — so a timer the operator set and
/// can watch counting down is left alone. It was being cleared by the same
/// branch, which made a click on "off" drop a deadline without saying so.
fn gate_arm_clears_stop_after(secs: Option<u16>) -> bool {
    secs.is_some()
}

/// The silence auto-split gate's state, carried from one frame to the next.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(in crate::app) struct RecGate {
    /// When the current run of silence inside a recording began.
    pub silent_since: Option<i64>,
    /// When a start was asked for and has not yet been seen to take.
    pub start_pending: Option<i64>,
    /// Whether a file was being written on the previous frame, so a stop the
    /// gate did not order can be told from one it did.
    pub was_recording: bool,
    /// A stop the gate did not order, or a start that never took, holds the next
    /// start off until the band goes quiet again.
    pub hold_off: bool,
    /// Whether the stop in flight is one this gate asked for.
    ///
    /// The gate closes a file on its own after the hold of silence, and the
    /// operator can stop one by hand at the same moment; from the next frame
    /// alone the two are one observation — a recording that was running and now
    /// is not, while a signal is present. Reading the gate's own stop as a
    /// manual one holds the next transmission off, so the transmission that
    /// ended the silence run is the one that gets dropped. This says which, and
    /// is carried until the stop has been seen to take.
    pub stop_asked: bool,
}

/// How long a requested start is waited for before it is judged failed, so a
/// recorder that will not start is not re-asked every frame.
const REC_START_TIMEOUT_S: i64 = 3;

/// The REC chip's fill while a file is being written: the alert red breathing
/// between full and a little under two thirds, once every 1.6 s.
///
/// Armed is a steady outline and recording is a moving light, so the two are
/// told apart at a glance without spelling it out on the chip, whose width the
/// strip has reserved for the four letters `REC`. The top of the breath is the
/// plain alert red, so the brightest instant matches every other alert in the
/// program and only the off-beat is dimmer.
fn rec_chip_fill(now: f64) -> Color32 {
    const PERIOD_S: f64 = 1.6;
    let phase = (now / PERIOD_S * std::f64::consts::TAU).sin() as f32 * 0.5 + 0.5;
    let k = 0.6 + 0.4 * phase.clamp(0.0, 1.0);
    let c = crate::theme::ALERT();
    Color32::from_rgb(
        (c.r() as f32 * k).round() as u8,
        (c.g() as f32 * k).round() as u8,
        (c.b() as f32 * k).round() as u8,
    )
}

/// The silence auto-split decision for one frame:
/// `(the state to carry, start a recording, stop the recording)`.
///
/// `signal` is the receiver's squelch — true while the passband is at or above
/// the operator's threshold. While `hold_s` is armed the MP3 recording follows
/// it: a signal that is not already being recorded starts a file, and a file
/// that has been silent for `hold_s` seconds is closed. `silent_since` carries
/// the start of the current run between frames and the returned value replaces
/// it, so a run is measured across frames rather than restarted each one.
///
/// Off (`hold_s == None`) is inert whatever the signal and the recording do,
/// which is what makes disarming leave a manual recording alone.
///
/// The state is carried in one value rather than a handful of fields so the
/// whole decision stays in one place and one test can drive it frame by frame.
fn rec_gate_tick(
    now: i64,
    hold_s: Option<u16>,
    recording: bool,
    signal: bool,
    mut st: RecGate,
) -> (RecGate, bool, bool) {
    let Some(hold) = hold_s else { return (RecGate::default(), false, false) };

    // A start that never took (the recorder refused, or something else owns
    // it): stop asking until the band goes quiet, rather than re-sending the
    // command every frame.
    if !recording
        && let Some(at) = st.start_pending
        && now - at >= REC_START_TIMEOUT_S
    {
        return (RecGate { hold_off: true, ..RecGate::default() }, false, false);
    }

    // A stop this gate ordered and has not yet seen take. The recorder answers
    // a frame or two later and the next transmission can be up before it has, so
    // the marker is carried across those frames rather than being a one-frame
    // flag. No silence run starts meanwhile: the file is still closing, and a run
    // begun now would ask a second time to stop a recording already on its way
    // out. Once the recording is seen to be gone the stop is finished with, and
    // because it was ours it is not a manual one — both markers go, so a signal
    // present now is the next transmission and is recorded like any other.
    if st.stop_asked {
        if recording {
            return (
                RecGate { stop_asked: true, was_recording: true, ..RecGate::default() },
                false,
                false,
            );
        }
        st = RecGate::default();
    }

    // A recording that stopped while a signal was present was stopped by hand:
    // the gate's own stop only ever fires after the hold of silence, and that
    // case returned above. Hold off until the band goes quiet, so a manual stop
    // is not undone next frame.
    if st.was_recording && !recording && signal && st.start_pending.is_none() {
        return (RecGate { hold_off: true, ..RecGate::default() }, false, false);
    }

    if st.hold_off {
        if !signal {
            // Quiet again: re-arm, ready for the next transmission.
            return (RecGate::default(), false, false);
        }
        return (
            RecGate { was_recording: recording, hold_off: true, ..RecGate::default() },
            false,
            false,
        );
    }

    if signal {
        if recording {
            // Written, and the signal ended any silence run there was.
            return (RecGate { was_recording: true, ..RecGate::default() }, false, false);
        }
        // Not recording with a signal present: ask to start, once.
        match st.start_pending {
            Some(at) => (RecGate { start_pending: Some(at), ..RecGate::default() }, false, false),
            None => (RecGate { start_pending: Some(now), ..RecGate::default() }, true, false),
        }
    } else if !recording {
        // Silence with nothing recording is just a quiet band, not a run.
        (RecGate::default(), false, false)
    } else {
        match st.silent_since {
            Some(since) if now - since >= i64::from(hold) => {
                (RecGate { stop_asked: true, ..RecGate::default() }, false, true)
            }
            other => (
                RecGate {
                    silent_since: other.or(Some(now)),
                    was_recording: true,
                    ..RecGate::default()
                },
                false,
                false,
            ),
        }
    }
}

fn tx_rows_w_for(ui: &egui::Ui, keyer: bool, side_col_w: f32) -> f32 {
    let (row1, row2) = tx_rows_fixed_w(ui, keyer);
    row1.max(row2)
        + STRIP_RAIL_W
        + TX_MIC_GAP
        + side_col_w
        + 2.0 * crate::chrome::MODULE_MARGIN_X
        + 4.0
}

/// What egui draws a slider's or drag-value's readout as: the value's text in
/// button padding, never narrower than the style's interact size. Measured
/// from the style rather than pinned to a literal, because both figures move
/// with the tier.
/// The width of the squelch rail's readout, at the longest either of its two
/// forms reads: the dBFS threshold at its deepest, or the radio's own squelch
/// as a percentage.
fn sql_readout_w(ui: &egui::Ui) -> f32 {
    let sql_readout = format!("{:.0}", sdroxide_types::SQUELCH_OPEN_DB);
    value_field_w(ui, &sql_readout).max(value_field_w(ui, "100%"))
}

fn value_field_w(ui: &egui::Ui, text: &str) -> f32 {
    let w = crate::chrome::text_width(ui, text, egui::TextStyle::Body.resolve(ui.style()))
        + 2.0 * ui.spacing().button_padding.x;
    w.max(ui.spacing().interact_size.x)
}

/// One of the RX box's dB rails — a front-end gain stage or the manual gain
/// the AGC falls back to — with its readout beside it. Pinned at
/// [`STRIP_RAIL_W`]; volume and squelch ([`LEVEL_RAIL_W`]) take the stretch.
///
/// The readout is priced at a sample wider than any rig's gain range formats
/// to rather than derived from the range, and deliberately: egui picks the
/// number of decimals it shows from the rail's *gradient* — dB per point —
/// so what the box would have to reserve moves with the rail length as well
/// as with the range. A few points of slack buys a figure that holds for
/// every rig, and one that does not change as the rail is dragged.
fn readout_rail_w(ui: &egui::Ui) -> f32 {
    STRIP_RAIL_W + MODULE_ROW_SPACING + value_field_w(ui, RAIL_READOUT)
}

/// What the operator did to a [`gain_rail`] this frame.
struct RailEdit {
    /// The rail was moved; the new figure is in `db`.
    moved: bool,
    /// The label was clicked — only ever true for a label that is a switch.
    label_clicked: bool,
}

/// One front-end gain stage on the receive row: its label and its rail,
/// inert while a hardware AGC owns the stage. Says whether the operator
/// moved it this frame, with the new figure in `db`.
///
/// `switch` makes the label a switch as well: `Some(on)` draws it clickable,
/// lit like a selected chip while `on`, and reports the click. The label keeps
/// the size of a plain one, so the row is as wide as it was measured to be.
#[allow(clippy::too_many_arguments)]
fn gain_rail(
    ui: &mut egui::Ui,
    narrow: bool,
    g: &GainElement,
    label: &str,
    hint: &str,
    hardware_agc: bool,
    switch: Option<bool>,
    db: &mut f64,
) -> RailEdit {
    let label_clicked = match switch {
        None => {
            ui.label(label).on_hover_text(hint);
            false
        }
        Some(on) => {
            // Reserved first so the lit backing lands behind the text.
            let backing = ui.painter().add(egui::Shape::Noop);
            let text = if on {
                RichText::new(label).color(crate::theme::INK_ON_CYAN())
            } else {
                RichText::new(label)
            };
            let resp = ui
                .add(egui::Label::new(text).selectable(false).sense(egui::Sense::click()))
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(hint);
            if on {
                ui.painter().set(
                    backing,
                    egui::Shape::rect_filled(
                        resp.rect.expand2(egui::vec2(3.0, 1.0)),
                        3.0,
                        crate::theme::CYAN(),
                    ),
                );
            } else if resp.hovered() {
                ui.painter().hline(
                    resp.rect.x_range(),
                    resp.rect.bottom(),
                    (1.0, ui.visuals().text_color()),
                );
            }
            resp.clicked()
        }
    };
    let step = if g.step_db > 0.0 { g.step_db } else { 1.0 };
    // Every gain rail at one pinned length, a little shorter than
    // volume and squelch, which take the box's stretch (HDZ
    // 2026-11-09: "Länge … gleich", then "Lautstärke und Squelch
    // müssen etwas länger"); in a menu `control_row` sizes them.
    // The readout is a bare number — the unit is in the hint — so
    // the field stays small.
    let moved = ui
        .scope(|ui| {
            if !narrow {
                ui.spacing_mut().slider_width = STRIP_RAIL_W;
            }
            ui.add_enabled_ui(!hardware_agc, |ui| {
                crate::chrome::slider_wheel(
                    crate::chrome::slider_readout(
                        ui,
                        value_field_w(ui, RAIL_READOUT),
                        // A bare number: three rails fit the strip only
                        // without a unit on each readout. The unit is in
                        // the hint — and a stage counted in steps says so
                        // there — so no step index reads as "dB".
                        Slider::new(&mut *db, g.min_db..=g.max_db)
                            .step_by(step)
                            .fixed_decimals(usize::from(step.fract() != 0.0)),
                    ),
                    db,
                    g.min_db..=g.max_db,
                    step,
                )
            })
            .inner
        })
        .inner
        .on_hover_text(hint)
        .on_disabled_hover_text(hint)
        .changed();
    RailEdit { moved, label_clicked }
}

/// The widest figure a rail's readout shows: a gain or attenuation to a
/// tenth, without the unit.
const RAIL_READOUT: &str = "-88.8";

/// The volume rail's label.
const VOL_ICON: &str = "🔊";

/// Volume and squelch rails' floor in the RX box: a little longer than the
/// gain rails ([`STRIP_RAIL_W`]), and they alone take the box's stretch.
/// Four fifths of what they were at both ends, floor and cap
/// ([`LEVEL_STRETCH_MAX`]), so the box leaves the room to its neighbours.
// Why: HDZ 2026-11-09: "Lautstärke und Squelch müssen etwas länger".
//      HDZ 2026-11-10: "die Regler können 20 % kürzer sein, beide, um Platz
//      zu schaffen".
const LEVEL_RAIL_W: f32 = (STRIP_RAIL_W + 16.0) * 0.8;
/// How much the RX box may add to its Vol and SQL rails: the cap that puts the
/// longest rail at four fifths of `STRIP_RAIL_W + 16 + RAIL_STRETCH_MAX`, the
/// length it had before.
const LEVEL_STRETCH_MAX: f32 = (STRIP_RAIL_W + 16.0 + RAIL_STRETCH_MAX) * 0.8 - LEVEL_RAIL_W;

/// The column the Vol icon and the SQL label stand in: as wide as the wider
/// of the two, so both rails start at one x and, being one length, end at one.
// Why: HDZ 2026-11-10: "der Lautstärkeregler und der Squelch-Regler sollten
//      links genau exakt ausgerichtet sein … und sollten rechts auch exakt
//      gleich enden".
fn level_label_w(ui: &egui::Ui) -> f32 {
    let label =
        |s: &str| crate::chrome::text_width(ui, s, egui::TextStyle::Body.resolve(ui.style()));
    label(VOL_ICON).max(label("SQL"))
}

/// A Vol or SQL label in its [`level_label_w`] column, left-aligned.
fn level_label(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let (w, h) = (level_label_w(ui), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(
        egui::vec2(w, h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(w);
            ui.label(text)
        },
    )
    .inner
}

/// How many of a front end's gain stages the receive row carries.
const BAR_GAIN_STAGES: usize = 3;

/// A rail's label: "Gain" where the front end has the one stage, else the
/// stage's own name cut short — prefixes that only say which backend it is
/// dropped, the tuner called RF, four letters at most (HDZ 2026-11-09: "knapp
/// beschriften").
fn gain_label(name: &str, stages: usize) -> String {
    if stages <= 1 {
        return tr!("topbar-gain");
    }
    let n = ["KIWI", "RSP", "SPY", "AUX"].iter().find_map(|p| name.strip_prefix(p)).unwrap_or(name);
    let n = if n == "TUNER" { "RF" } else { n };
    n.chars().take(4).collect()
}

/// A front-end switch drawn as a chip in the receive row: a pseudo gain
/// element whose value walks `labels` on each click.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct FrontChip {
    pub element: &'static str,
    /// What the chip reads at each value, 0 first.
    pub labels: &'static [&'static str],
}

impl FrontChip {
    const HACKRF_AMP: FrontChip =
        FrontChip { element: sdroxide_types::HackRfConfig::AMP_ELEMENT, labels: &["AMP", "AMP"] };
    const RX888_VGA_RANGE: FrontChip = FrontChip {
        element: sdroxide_types::Rx888Config::VGA_RANGE_ELEMENT,
        labels: &["AUTO", "LOW", "HIGH"],
    };
    /// The R828D's own gain loops, lit while they run. AUTO, the word
    /// Settings → Radio uses for the same switch.
    const RX888_TUNER_AGC: FrontChip = FrontChip {
        element: sdroxide_types::Rx888Config::TUNER_AGC_ELEMENT,
        labels: &["AUTO", "AUTO"],
    };
    /// The AD9361's gain control, one label per `PlutoAgc::code`: LNA MAN is
    /// manual (the rail beside it is live), LNA SLOW the slow-attack loop,
    /// LNA FAST the fast one. A click walks MAN → SLOW → FAST → MAN; hybrid
    /// (LNA HYB), which needs an external pin to do anything, is only shown,
    /// never stepped to.
    // Why: HDZ 2026-12-04: „er sollte in der oberfläche halt agc slow mid fast
    //      und aus anbieten“, then „ja chip mit auto“ — the AD9361 has no middle
    //      speed, so slow attack is the automatic setting.
    // Every state named, MAN included, and named for the hardware gain: the
    // receive row also carries the demodulator's AGC (slow/med/fast), and a
    // bare AUTO/FAST beside it read as the same control.
    // Why: HDZ 2026-12-04: „der pluto toggel muss als chip zeigen slow … fast
    //      und manuel nicht auto … agc und die stelle sind nicht wirklich klar
    //      unterschieden, da muss dann stehen LNA: …“. The AD9361 has no
    //      medium loop; HYB answers an external pin and is never stepped to.
    const PLUTO_AGC: FrontChip = FrontChip {
        element: sdroxide_types::PlutoConfig::AGC_ELEMENT,
        labels: &["LNA MAN", "LNA SLOW", "LNA FAST", "LNA HYB"],
    };
}

/// Which of an RX-888's two control sets the receive row carries.
///
/// The receiver has two inputs on one ADC, and each answers to its own
/// stages: on HF the step attenuator and the VGA, which the driver holds at a
/// fixed setting while the R828D tuner feeds the ADC; on VHF the tuner's gain,
/// which does nothing on HF. A bar showing one set on both bands leaves a dead
/// control on the other, so the set follows the band the receiver reports —
/// and the automatic crossover moves that with the dial.
// Why: HDZ 2026-11-15: „wenn der Modus umschaltet, dann muss ein anderer
//      Regler ins Bedienpanel“
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum Rx888Panel {
    /// ATT and VGA rails, the VGA range chip.
    Hf,
    /// The tuner gain rail and its AUTO chip.
    Vhf,
}

impl Rx888Panel {
    /// The set for the band the receiver reports. HF while it reports none —
    /// before its first state, or from a server that predates the report —
    /// which is what the bar always showed.
    pub(in crate::app) fn for_band(on_vhf: Option<bool>) -> Rx888Panel {
        if on_vhf == Some(true) { Rx888Panel::Vhf } else { Rx888Panel::Hf }
    }

    /// Whether the gain stage `name` is drawn as a rail in this set.
    pub(in crate::app) fn carries(self, name: &str) -> bool {
        let tuner = name == sdroxide_types::Rx888Config::TUNER_GAIN_ELEMENT;
        match self {
            Rx888Panel::Hf => !tuner,
            Rx888Panel::Vhf => tuner,
        }
    }

    /// The switch drawn as a chip beside the rails.
    pub(in crate::app) fn chip(self) -> FrontChip {
        match self {
            Rx888Panel::Hf => FrontChip::RX888_VGA_RANGE,
            Rx888Panel::Vhf => FrontChip::RX888_TUNER_AGC,
        }
    }
}

/// A chip on the RX box's chip run: everything that follows the SQL rail, in
/// the order it is drawn.
///
/// One list is measured ([`rx_rows`]) and drawn ([`SdroxideApp::rx_chip`]), so
/// a chip the box never reserved room for cannot be added to it. The DRM chip
/// was: the box drew it past its own right edge, pushed the boxes beside it
/// along the row and cost the System box its last chips over the edge of the
/// window (issue #152) — exactly what ANC and MONO had done before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RxChip {
    /// The receive filter: width, edges and the mode's presets.
    Bw,
    Nb,
    Anc,
    Nr,
    /// Binaural (pseudo-stereo) CW audio.
    Bin,
    Mute,
    /// The CW peak filter (APF): CW only.
    Apf,
    Rec,
    /// ELAD FDM-DUO only: hear an over keyed at the radio's own microphone
    /// (AJ3G, 13 Nov 2026: right of REC on the VOL/SQL bar).
    Mic,
    /// WFM's stereo pilot.
    Stereo,
    /// WFM's RDS subcarrier.
    Rds,
    /// The DRM decoder's state.
    Drm,
    /// The HD Radio decoder's state.
    Hd,
    /// NFM's sub-audible tone.
    Tone,
    /// The way back to the mode's own settings, drawn only while they differ
    /// ([`SdroxideApp::mode_defaults_chip`]) but reserved in every mode.
    Defaults,
}

/// The side of the square the defaults chip is drawn in: as tall as the chips
/// beside it, and no wider — see [`crate::chrome::chip_reset`] for why it is an
/// arrow and not a word.
fn defaults_chip_side(ui: &egui::Ui) -> f32 {
    crate::chrome::chip_height(ui, None)
}

impl RxChip {
    /// Whether this chip's rows are inlined at the bottom of the menu column
    /// instead of being drawn as a chip there ([`SdroxideApp::rx_controls`]).
    ///
    /// True for every chip whose click opens a *second* popup. egui counts a
    /// click on one of those as a click outside the menu the chip was drawn
    /// in, so the menu closes, the chip goes with it, and the popup it was
    /// opening never appears — the control is simply dead on any layout narrow
    /// enough to fold the receiver box into a menu. That is what happened to
    /// the filter picker, then to the NR engine picker, and then to REC
    /// (issue #388), so the answer lives here where the invariant can be
    /// tested rather than in three `if narrow` branches.
    fn inlined_in_a_menu(self) -> bool {
        matches!(self, Self::Bw | Self::Rec | Self::Apf)
    }

    /// The widest label the chip ever wears, which is what the box reserves
    /// for it: a chip whose label follows what it is reading — the tone chip —
    /// must not change the width of the box around it as signals come and go.
    fn width_label(self) -> std::borrow::Cow<'static, str> {
        match self {
            // A width, so the label follows what it is reading — and unlike
            // the others it changes *shape* as well as digits, because the
            // modes span six decades. `width` prices it against every form
            // rather than against this one sample of them.
            Self::Bw => "BW 888k",
            Self::Nb => "NB",
            Self::Anc => "ANC",
            Self::Nr => "NR",
            Self::Bin => "BIN",
            Self::Mute => return tr!("topbar-mute").into(),
            Self::Apf => "APF",
            Self::Rec => "REC",
            Self::Mic => super::duo_power::MIC_CHIP,
            Self::Stereo => "ST",
            Self::Rds => "RDS",
            Self::Drm => "DRM",
            Self::Hd => "HD",
            // Armed but silent — the dot marks the tone as a requirement
            // rather than a decode, and a DCS code reads longer than any
            // CTCSS tone.
            Self::Tone => "·D023N",
            // No label at all: it is a painted arrow, and `width` prices it as
            // the square it is drawn in.
            Self::Defaults => "",
        }
        .into()
    }

    fn width(self, ui: &egui::Ui) -> f32 {
        if self == Self::Defaults {
            return defaults_chip_side(ui);
        }
        if self == Self::Bw {
            // Every scale `bw_chip_label` can reach, at the widest digits: a
            // 250 Hz CW filter and the two megahertz an ADS-B receiver reads
            // are both "the filter", and a chip reserved for one of them would
            // move the whole box on the way to the other.
            return ["BW 888", "BW 8.8k", "BW 888k", "BW 8.8M"]
                .iter()
                .map(|s| crate::chrome::chip_width(ui, s, None))
                .fold(0.0, f32::max);
        }
        crate::chrome::chip_width(ui, &self.width_label(), None)
    }
}

/// The width the DIV box wants: its two rows, whichever is wider.
///
/// A free function of nothing but the style, like [`tx_rows_fixed_w`], so
/// `the_diversity_box_fits_its_rows` can price it without an app around it.
/// The mode chip is measured at its longer label, because it cycles between
/// the two and a box that shrank under the shorter one would move everything
/// beside it every time the filter was switched.
fn div_rows_w(ui: &egui::Ui) -> f32 {
    let gap = MODULE_ROW_SPACING;
    let top = crate::chrome::text_width(ui, "DIV", egui::FontId::proportional(11.0))
        + gap
        + crate::chrome::chip_width(ui, DIV_MODE_LABELS[1], None)
        + gap
        + crate::chrome::chip_width(ui, &tr!("topbar-hold"), None)
        + gap
        + crate::chrome::chip_width(ui, &tr!("topbar-restart"), None);
    let bottom = crate::chrome::text_width(
        ui,
        &tr!("topbar-adapt"),
        egui::TextStyle::Body.resolve(ui.style()),
    ) + gap
        + STRIP_RAIL_W;
    top.max(bottom) + 2.0 * crate::chrome::MODULE_MARGIN_X
}

/// The passband width the operator reads off the BW chip.
///
/// The span between the edges everywhere except ISB, where the two sidebands
/// are separate transmissions carrying different audio into different ears:
/// there the width that means anything is the width of *one* of them, which is
/// also what the mode's presets are labelled with.
fn filter_width_hz(mode: Mode, lo: f32, hi: f32) -> f32 {
    if mode == Mode::Isb { hi.abs().max(lo.abs()) } else { (hi - lo).abs() }
}

/// Where a typed width puts the two edges.
///
/// Three rules, because a passband means three different things. A channel
/// about the carrier grows either side of it. A mode whose signal sits on a
/// tone of its own — CW at the sidetone pitch, RTTY on its mark/space pair —
/// grows about that tone, so widening a CW filter does not walk the note
/// towards one edge. Everything else is a sideband: the cut nearest the
/// carrier is a property of the transmission and stays where it is, and the
/// far edge is what moves — which is how a rig's own bandwidth control behaves.
fn width_to_edges(mode: Mode, lo: f32, hi: f32, width: f32) -> (f32, f32) {
    if mode == Mode::Isb {
        return (-width, width);
    }
    if mode.filter_symmetric() {
        return (-width / 2.0, width / 2.0);
    }
    if mode.keeps_own_tx_offset() {
        let centre = (lo + hi) / 2.0;
        return (centre - width / 2.0, centre + width / 2.0);
    }
    if lo.abs() <= hi.abs() { (lo, lo + width) } else { (hi - width, hi) }
}

/// A custom preset's edges made into a passband the mode can use: low below
/// high by at least the grips' floor, and a channel about the carrier for the
/// modes whose filter is one, the same rule the edge fields follow.
fn preset_shape(mode: Mode, lo: f32, hi: f32) -> (f32, f32) {
    let max = mode.max_filter_hz();
    let (lo, hi) = (lo.min(hi).clamp(-max, max), lo.max(hi).clamp(-max, max));
    if mode.filter_symmetric() {
        let half = lo.abs().max(hi.abs()).max(crate::input::MIN_FILTER_HZ / 2.0);
        return (-half, half);
    }
    if hi - lo < crate::input::MIN_FILTER_HZ {
        (lo, lo + crate::input::MIN_FILTER_HZ)
    } else {
        (lo, hi)
    }
}

/// A preset's edges, once the operator's own station is accounted for.
///
/// Taken as written everywhere but CW, where the table is drawn about the
/// 700 Hz default sidetone. An operator copying at 500 wants that same width
/// about *their* pitch; handing them the table verbatim would put the note
/// they are listening for on the edge of the filter, or outside it.
fn preset_edges(mode: Mode, lo: f32, hi: f32, cw_pitch_hz: f32) -> (f32, f32) {
    if mode != Mode::Cw {
        return (lo, hi);
    }
    let half = (hi - lo).abs() / 2.0;
    (cw_pitch_hz - half, cw_pitch_hz + half)
}

/// What the BW popup's preset editor is holding: which chip, and the label and
/// edges typed so far.
#[derive(Debug, Clone)]
pub(in crate::app) struct PresetEdit {
    mode: Mode,
    slot: usize,
    label: String,
    lo: f32,
    hi: f32,
}

/// The BW chip's label: `BW 2.7k`, `BW 500`, `BW 1.2M`.
///
/// Three scales because the modes span six decades — a 250 Hz CW filter and
/// the 2 MHz an ADS-B receiver reads are both "the filter" — and a figure in
/// bare hertz stops being readable somewhere above ten kilohertz.
fn bw_chip_label(mode: Mode, lo: f32, hi: f32) -> String {
    let w = filter_width_hz(mode, lo, hi);
    if w >= 1_000_000.0 {
        format!("BW {:.1}M", w / 1e6)
    } else if w >= 10_000.0 {
        format!("BW {:.0}k", w / 1e3)
    } else if w >= 1_000.0 {
        format!("BW {:.1}k", w / 1e3)
    } else {
        format!("BW {w:.0}")
    }
}

fn bw_chip_hint(mode: Mode, lo: f32, hi: f32) -> String {
    let edges = tr!("topbar-filter-edges", lo = format!("{lo:.0}"), hi = format!("{hi:.0}"));
    let what = if mode == Mode::Isb {
        tr!(
            "topbar-filter-isb",
            width = format!("{:.0}", filter_width_hz(mode, lo, hi)),
            edges = edges.to_string()
        )
    } else {
        tr!(
            "topbar-filter-width",
            width = format!("{:.0}", filter_width_hz(mode, lo, hi)),
            edges = edges.to_string()
        )
    };
    tr!("topbar-filter-hint", what = what.to_string())
}

/// The RX box's chip run in a mode: the six every mode carries, then whatever
/// the mode itself brings — a subcarrier to read, a tone to gate on.
///
/// `mic` adds the FDM-DUO's MIC A chip right of REC (see [`RxChip::Mic`]).
/// `rig_audio` is a rig whose own demodulated audio is what is heard, where
/// the CW peak filter would have nothing to work on and its chip no room.
fn rx_chips(mode: Mode, mic: bool, rig_audio: bool) -> Vec<RxChip> {
    // MONO is not among them: it is the *recording's* channel layout, and it
    // now sits beside the recording controls it belongs to, inside the REC
    // popup (issue #217). That is also one chip fewer on a strip that has to
    // fit on a 1366-pixel screen (issue #211).
    let mut chips =
        vec![RxChip::Bw, RxChip::Nb, RxChip::Anc, RxChip::Nr, RxChip::Mute, RxChip::Rec];
    if mic {
        chips.push(RxChip::Mic);
    }
    // No auto-notch on broadcast audio, where what it cancels is the programme
    // (issue #434).
    if !mode.auto_notch_applies() {
        chips.retain(|c| *c != RxChip::Anc);
    }
    // Binaural audio goes where it is worth a permanent button: CW, where the
    // signal is a tone and so placing it by pitch places the signal, and SSB,
    // where what it buys is the decorrelated noise around the voice
    // (Mode::binaural_audio). It rides ahead of MUTE rather than on the end,
    // beside the other things done to the audio on its way to the ear.
    if mode.binaural_audio() {
        chips.insert(4, RxChip::Bin);
    }
    // The CW peak filter in CW alone, where there is a pitch to peak on. Ahead
    // of MUTE too, beside the other things done to the audio.
    if mode == Mode::Cw && !rig_audio {
        let at = chips.iter().position(|c| *c == RxChip::Mute).unwrap_or(chips.len());
        chips.insert(at, RxChip::Apf);
    }
    match mode {
        // Only WFM has a stereo pilot to lock or an RDS subcarrier to decode.
        Mode::Wfm => chips.extend([RxChip::Stereo, RxChip::Rds]),
        // Only DRM has a decoder whose state is worth a light of its own.
        Mode::Drm => chips.push(RxChip::Drm),
        // The same for HD Radio, which can hold sync without decoding audio.
        Mode::HdRadio => chips.push(RxChip::Hd),
        // Only NFM carries a sub-audible tone.
        Mode::Nfm => chips.push(RxChip::Tone),
        _ => {}
    }
    // Last, and in every mode, whether or not it is showing: it comes and goes
    // as the operator turns a switch or drags the squelch, and a box that
    // widened under that click would re-break the strip — and, before it was
    // counted here at all, ran the RX box's row past its own edge and pushed
    // the boxes after it off the window. Last, too, so the gap it leaves when
    // it is not drawn is at the end of a row rather than in the middle of one.
    chips.push(RxChip::Defaults);
    chips
}

/// How the RX box lays itself out: where its chip run breaks between the two
/// rows, and what each row comes to once it has — gaps included, measured
/// against the live style.
#[derive(Debug, Clone, Copy)]
struct RxRows {
    /// How many of [`rx_chips`] ride up on the receive row. The rest follow
    /// the SQL rail on the row below.
    lifted: usize,
    receive: f32,
    noise: f32,
}

impl RxRows {
    /// The box is as wide as its wider row.
    fn w(&self) -> f32 {
        self.receive.max(self.noise)
    }
}

/// Measure the RX box's two rows and pick where the chip run breaks between
/// them. A free function of the state that changes them, like
/// [`tx_rows_fixed_w`], so `the_condensed_rx_box_fits_its_rows` can price
/// every combination without an app around it.
///
/// The rows are not a fixed division of the controls, because the receive row
/// is the one that varies with the *rig*: a front-end gain rail where there is
/// a gain to set, a decimation chip where there is a span to throw away, the
/// AGC chip and the manual rail behind it where the mode has an AGC at all. On
/// an SDR in SSB that row is full; on a CAT rig on a sound card in DRM — no
/// gain, no decimation, no AGC — it is a volume rail and nothing else, while
/// the row beneath it carries every chip in the box. The box hugs its wider
/// row, so that shape spends half of the box on nothing and charges the strip
/// for it: with the DRM chip on the end of the noise row it ran the RX box
/// into the boxes beside it and pushed the last of them off the window.
///
/// So the chips fill the receive row's tail while that leaves the box
/// narrower, and the run breaks wherever the wider row is narrowest. A rig
/// whose receive row is already full lifts nothing and is laid out exactly as
/// before; a bare one comes out a third narrower, which is often the
/// difference between the strip packing into two rows and taking a third.
#[allow(clippy::too_many_arguments)]
fn rx_rows(
    ui: &egui::Ui,
    rails: &[String],
    front: &[&[&str]],
    decim: bool,
    agc_off: bool,
    mode: Mode,
    mic: bool,
    rig_audio: bool,
) -> RxRows {
    let g = MODULE_ROW_SPACING;
    // The Vol and SQL rails, which is what the box's stretch lengthens — so
    // they are priced at the floor they fall back to, not the style width.
    let rail = LEVEL_RAIL_W;
    let label =
        |s: &str| crate::chrome::text_width(ui, s, egui::TextStyle::Body.resolve(ui.style()));
    let chip = |s: &str| crate::chrome::chip_width(ui, s, None);

    // Receive: volume, the front-end gain rail where the rig has one, the
    // decimation chip, the AGC chip, and the manual rail behind it.
    let mut receive = level_label_w(ui) + g + rail;
    for name in rails {
        receive += g + label(name) + g + readout_rail_w(ui);
    }
    for labels in front {
        receive += g + labels.iter().map(|l| chip(l)).fold(0.0, f32::max);
    }
    if decim {
        // "DEC off" and "DEC /64" measure much the same, so the chip has one
        // width whatever it is set to — it either rides this row or, on a
        // radio with no span to spare, is not drawn at all.
        receive += g + chip(&tr!("topbar-dec-off")).max(chip("DEC /64"));
    }
    // At the widest of the four settings, so the box does not change width —
    // and the strip does not re-break its rows — as the AGC is cycled. In FM
    // and DRM the chain bypasses the AGC and neither the chip nor the manual
    // rail is drawn at all (Mode::audio_agc).
    if mode.audio_agc() {
        receive +=
            g + AgcMode::ALL.iter().map(|a| chip(&format!("AGC {}", a.tr()))).fold(0.0, f32::max);
        if agc_off {
            receive += g + label(&tr!("topbar-man")) + g + readout_rail_w(ui);
        }
    }

    // Filter / noise: the squelch rail and its readout — the deepest threshold
    // is the longest the dBFS one reads, "off" at the bottom of the range being
    // shorter. Priced against the *radio's* readout as well, and always: which
    // of the two rails is drawn is the front end's answer, and a front end can
    // be swapped under a running window (`Engine::adopt_source`), so a box
    // sized for one of them would change width when the operator applied a new
    // interface.
    let noise = level_label_w(ui) + g + rail + g + sql_readout_w(ui);

    // Then the run itself. Each chip is priced at its widest label, so the box
    // does not breathe as a decode comes and goes (see [`RxChip::width_label`])
    // and the run does not re-break under the operator's cursor.
    let chips: Vec<f32> = rx_chips(mode, mic, rig_audio).iter().map(|c| g + c.width(ui)).collect();
    let all: f32 = chips.iter().sum();
    // Ties keep a chip where it is, so the layout every rig has always had —
    // the whole run under the SQL rail — is what comes back unless lifting a
    // chip out of it genuinely buys width.
    let mut best = RxRows { lifted: 0, receive, noise: noise + all };
    let mut up = 0.0;
    for (i, w) in chips.iter().enumerate() {
        up += w;
        let cand = RxRows { lifted: i + 1, receive: receive + up, noise: noise + all - up };
        if cand.w() < best.w() {
            best = cand;
        }
    }
    best
}

/// The natural width of the RIT/XIT offset row: the chips at their labels and
/// the Hz fields at their design width, with the box's row spacing between
/// them. A receive-only rig draws no XIT.
fn vfo_offsets_w(ui: &egui::Ui, tx_capable: bool) -> f32 {
    let g = MODULE_ROW_SPACING;
    let rit = crate::chrome::chip_width(ui, "RIT", None) + g + HZ_FIELD_W;
    if tx_capable {
        rit + g + crate::chrome::chip_width(ui, "XIT", None) + g + HZ_FIELD_W
    } else {
        rit
    }
}

/// The docked band column's narrowest width: below it the band chips go one
/// to a row.
const BAND_DOCK_MIN_W: f32 = 180.0;
/// The docked band column's widest: past it the column only takes width from
/// the waterfall, with nothing more to show for it.
const BAND_DOCK_MAX_W: f32 = 320.0;
/// What the docked column must leave the waterfall and the operating panel
/// under it: the narrowest window the undocked layout is laid out for, the
/// tablet tier's floor in [`crate::layout::tier_for`]. The panels below the
/// waterfall are built for that width and no less — with the column at its
/// default share of a 730 pt window, the FT8 QSO pane ran on under it.
const BAND_DOCK_WATERFALL_MIN_W: f32 = 600.0;

/// How wide the band/mode selector may be docked beside the panadapter in a
/// column `avail_w` points wide, or `None` where it cannot dock at all.
///
/// Never on a phone, where the chip keeps its popup; and only where the column
/// can have [`BAND_DOCK_MIN_W`] and still leave the waterfall
/// [`BAND_DOCK_WATERFALL_MIN_W`]. A window that narrows past that hides the
/// column until it widens again.
pub(in crate::app) fn band_dock_room(tier: crate::layout::Tier, avail_w: f32) -> Option<f32> {
    if tier == crate::layout::Tier::Phone {
        return None;
    }
    let room = (avail_w - BAND_DOCK_WATERFALL_MIN_W).min(BAND_DOCK_MAX_W);
    (room >= BAND_DOCK_MIN_W).then_some(room)
}

/// How tall the band/mode chip is drawn: a plain chip plus
/// [`BAND_MODE_EXTRA_H`], or as much of it as the row it stands in can spare.
/// The compact strips cut their rows to the point — a phone's frequency box is
/// [`PHONE_FREQ_H`] and no taller — and a chip that outgrew one would push the
/// box out of line with the S-meter beside it rather than stand out.
fn band_mode_h(ui: &egui::Ui) -> f32 {
    let base = crate::chrome::chip_height(ui, Some(BAND_MODE_TEXT));
    (base + BAND_MODE_EXTRA_H).min(ui.available_height().max(base))
}

/// What a click on the clipboard chip does, before it reaches the shell.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ClipClick {
    Copy,
    Paste,
    Clear,
}

impl ClipClick {
    fn into_act(self, load: impl FnOnce() -> super::Clip) -> super::ClipAct {
        match self {
            ClipClick::Copy => super::ClipAct::Copy(load()),
            ClipClick::Paste => super::ClipAct::Paste,
            ClipClick::Clear => super::ClipAct::Clear,
        }
    }
}

/// The clipboard chip's rule: left click fills the clipboard when it is
/// empty and pastes it when it is filled; right click empties it without
/// pasting.
// Why: HDZ 2026-11-12: "mit Rechtsklick wird es unverrichteter Dinge
//      gelöscht, links füllt auf oder überträgt".
fn clip_click(full: bool, left: bool, right: bool) -> Option<ClipClick> {
    if right {
        return full.then_some(ClipClick::Clear);
    }
    left.then_some(if full { ClipClick::Paste } else { ClipClick::Copy })
}

/// The clipboard's dial for its tooltip: MHz to the hertz, trailing zeros
/// dropped down to kHz, so `14.230 MHz`, `145.5375 MHz`.
fn clip_mhz(hz: f64) -> String {
    let s = format!("{:.6}", hz / 1e6);
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let frac = frac.trim_end_matches('0');
    format!("{int}.{frac:0<3} MHz")
}

/// The labels on the VFO box's top row, in the order they are drawn; the
/// clipboard chip only while another radio is open to paste onto.
///
/// DUPLEX is a transmit-side control and a receive-only front end does not pay
/// for it, exactly as it does not pay for XIT on the row below. TONE stays
/// either way: the receive tone squelch behind it belongs to the receiver.
fn vfo_chip_labels(tx_capable: bool, clip: bool) -> Vec<&'static str> {
    let mut labels = VFO_CHIPS.to_vec();
    if clip {
        labels.insert(2, CLIP_CHIP);
    }
    if tx_capable {
        labels.push(DUPLEX_CHIP);
    }
    labels.push(TONE_CHIP);
    labels
}

/// [`SdroxideApp::readout`]'s arithmetic, over the state alone — so what the
/// readout says on the air can be tested without an app around it.
fn readout_for(
    state: &RadioState,
    tx_on: bool,
    cw_qrg: bool,
    cw_pitch_hz: f32,
) -> (f64, Option<Color32>, f64) {
    let dial = state.active_freq_hz();
    // The transmit case first: while a repeater shift is putting RF somewhere
    // else, where it is going matters more than anything below.
    if tx_on && state.repeater.shift != Shift::Simplex {
        let offset = state.tx_freq_hz() - dial;
        return (dial + offset, Some(crate::theme::ALERT()), offset);
    }
    // CW read as the signal rather than as the dial, when asked for. A CW dial
    // sits a sidetone pitch below what is being copied, so this is the number
    // both operators would quote — the same one `Mode::on_air_hz` answers and
    // the CW panel already shows. The offset rides back with it, so a wheel
    // turn or a typed frequency still moves the dial by what the operator
    // changed rather than jumping it by the pitch.
    if cw_qrg && state.rx[0].mode == Mode::Cw {
        return (dial + f64::from(cw_pitch_hz), None, f64::from(cw_pitch_hz));
    }
    (dial, None, 0.0)
}

/// The S-meter's hover, with a line on the right-click menu while the trace
/// face shows.
fn smeter_hover(hover: String, shown: sdroxide_types::SmeterStyle) -> String {
    match shown {
        sdroxide_types::SmeterStyle::Trace => {
            format!("{hover}\n{}", tr!("smeter-trace-right-click"))
        }
        sdroxide_types::SmeterStyle::Snr => format!("{hover}\n{}", tr!("smeter-snr-hover")),
        _ => hover,
    }
}

/// The trace face's settings the right-click menu edits.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TraceSet {
    speed: Speed,
    newest_left: bool,
    lo: u8,
    hi: u8,
}

/// Right-click on the trace face: which way it flows, the S range its height
/// spreads over, and how fast it runs on the waterfall's five speed steps.
// Why: HDZ 2026-11-09: "S-Meter … auf Rechtsklick die Richtung umdrehen, die
//      Geschwindigkeit an den Waterfall ausrichten, die verschiedenen
//      Speed-Stufen einfach frech übernehmen"; then: "im Menü nicht ‚neu‘,
//      sondern Flow: rechts/links, und rechts daneben einen Regler, der unten
//      und oben anpassbar ist".
fn smeter_trace_menu(resp: &egui::Response, trace: &mut TraceSet) {
    resp.context_menu(|ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr!("smeter-trace-caption-flow"))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
            )
            .on_hover_text(tr!("smeter-trace-flow-hint"));
            // Flow names the way the plot moves: RIGHT puts the newest
            // reading at the left edge and the plot streams rightwards.
            for (left, label) in
                [(true, tr!("smeter-trace-flow-right")), (false, tr!("smeter-trace-flow-left"))]
            {
                if crate::chrome::chip(ui, trace.newest_left == left, label).clicked() {
                    trace.newest_left = left;
                }
            }
            ui.add_space(10.0);
            s_range_rail(ui, &mut trace.lo, &mut trace.hi)
                .on_hover_text(tr!("smeter-trace-range-hint"));
            ui.label(
                RichText::new(format!(
                    "{}–{}",
                    smeter::stop_label(trace.lo),
                    smeter::stop_label(trace.hi)
                ))
                .monospace()
                .size(10.0)
                .color(crate::theme::CYAN_DIM()),
            );
        });
        speed_row(
            ui,
            &tr!("smeter-trace-caption-speed"),
            &mut trace.speed,
            &Speed::WATERFALL,
            &tr!("smeter-trace-speed-hint"),
        );
    });
}

/// A rail with two knobs over the S scale's stops (S0…S9, +10…+60): the
/// bottom and the top of the trace's range. Each knob snaps to a stop; the
/// one nearer the pointer when the press starts is the one the drag moves,
/// and the two stay at least a stop apart.
fn s_range_rail(ui: &mut egui::Ui, lo: &mut u8, hi: &mut u8) -> egui::Response {
    let n = smeter::STOPS;
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(220.0, 18.0), egui::Sense::click_and_drag());
    let rail = rect.shrink2(egui::vec2(7.0, 0.0));
    let x_of = |i: u8| rail.left() + rail.width() * f32::from(i) / f32::from(n - 1);
    let stop_at = |x: f32| {
        (((x - rail.left()) / rail.width()) * f32::from(n - 1)).round().clamp(0.0, f32::from(n - 1))
            as u8
    };
    let grab = resp.id.with("upper");
    if let Some(pos) = resp.interact_pointer_pos() {
        // Which knob: chosen when the press starts and kept for the drag.
        let starting = resp.drag_started() || resp.clicked();
        let upper = match ui.data(|d| d.get_temp::<bool>(grab)).filter(|_| !starting) {
            Some(u) => u,
            None => {
                let u = (pos.x - x_of(*hi)).abs() < (pos.x - x_of(*lo)).abs();
                ui.data_mut(|d| d.insert_temp(grab, u));
                u
            }
        };
        let i = stop_at(pos.x);
        if upper {
            *hi = i.max(*lo + 1).min(n - 1);
        } else {
            *lo = i.min(*hi - 1);
        }
    }
    if resp.drag_stopped() || resp.clicked() {
        ui.data_mut(|d| d.remove::<bool>(grab));
    }
    let p = ui.painter();
    let dim = crate::theme::CYAN_DIM();
    let lit = crate::theme::CYAN();
    let y = rect.center().y;
    p.hline(rail.x_range(), y, egui::Stroke::new(2.0, dim.linear_multiply(0.5)));
    for i in 0..n {
        // S9 gets the long tick: where the S-units end and the 10 dB steps begin.
        let h = if i == 9 { 5.0 } else { 3.0 };
        p.vline(x_of(i), (y - h)..=(y + h), egui::Stroke::new(1.0, dim.linear_multiply(0.6)));
    }
    p.hline(x_of(*lo)..=x_of(*hi), y, egui::Stroke::new(3.0, lit));
    for i in [*lo, *hi] {
        p.circle_filled(egui::pos2(x_of(i), y), 5.5, lit);
    }
    resp
}

/// One row of the SPEC popup: a caption naming the setting, then a chip per
/// step of it. Chips rather than a `ComboBox` for the reason
/// [`SdroxideApp::spectrum_controls`] gives — a combo opened inside a popup
/// counts as a click outside it and closes it under the operator.
///
/// The caption carries the explanation, and each chip only what that step
/// does: the caption is where an operator who does not yet know what the row
/// is for will point, and a paragraph repeated on every chip is a paragraph
/// nobody reads.
fn speed_row(ui: &mut egui::Ui, caption: &str, value: &mut Speed, steps: &[Speed], hint: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(caption).size(10.0).color(crate::theme::CYAN_DIM()))
            .on_hover_text(hint);
        for step in steps {
            if crate::chrome::chip(ui, value == step, step.tr().to_uppercase()).clicked() {
                *value = *step;
            }
        }
    });
}

/// A speed row with no caption: the steps' words if they fit the row, else
/// TEMPO and the steps numbered 1, 2, 3 … with the word on each hover.
// Why: HDZ 2026-11-11: "Scroll brauchst du nicht schreiben: langsam, mittel,
//      schnell, schneller, noch schneller, ansonsten machst du Tempo 1 2 3 4 5".
fn speed_row_words_or_numbers(ui: &mut egui::Ui, value: &mut Speed, steps: &[Speed], hint: &str) {
    let gap = ui.spacing().item_spacing.x;
    let words: Vec<String> = steps.iter().map(|s| s.tr().to_uppercase()).collect();
    let need: f32 =
        words.iter().map(|w| crate::chrome::chip_width(ui, w, None) + gap).sum::<f32>() - gap;
    let fits = need <= ui.available_width();
    ui.horizontal_wrapped(|ui| {
        if !fits {
            ui.label(
                RichText::new(tr!("topbar-caption-tempo"))
                    .size(10.0)
                    .color(crate::theme::CYAN_DIM()),
            )
            .on_hover_text(hint);
        }
        for (i, (step, word)) in steps.iter().zip(&words).enumerate() {
            let label = if fits { word.clone() } else { (i + 1).to_string() };
            let r = crate::chrome::chip(ui, value == step, label);
            let r = if fits { r.on_hover_text(hint) } else { r.on_hover_text(word) };
            if r.clicked() {
                *value = *step;
            }
        }
    });
}

/// What a [`SpectrumDetail`] step is called on its chip: the column count it
/// asks for, which is the whole of what it means. Read off `columns()` rather
/// than written out again, so the chips can never disagree with the widths.
fn detail_chip_label(d: SpectrumDetail) -> String {
    match d.columns() {
        Some(c) => c.to_string(),
        None => tr!("topbar-auto").to_string(),
    }
}

/// The width both of the SPEC popup's boxes are drawn at: the widest row
/// either of them holds, or as much of it as a popup may be wide. Priced
/// rather than left to auto-size, so the two come out matching — a short box
/// beside a long one reads as an unfinished one — and so their rows wrap
/// against a width the layout knows. The rows are measured with one gap per
/// chip rather than one between them, which leaves the margin that keeps the
/// longest row off the edge.
fn panadapter_group_w(ui: &egui::Ui, in_menu: bool) -> f32 {
    let gap = ui.spacing().item_spacing.x;
    let chips = |labels: &[&str]| -> f32 {
        labels.iter().map(|l| crate::chrome::chip_width(ui, l, None) + gap).sum()
    };
    let caption =
        |t: &str| crate::chrome::text_width(ui, t, egui::FontId::proportional(10.0)) + gap;
    let speeds = |steps: &[Speed]| -> f32 {
        steps
            .iter()
            .map(|s| crate::chrome::chip_width(ui, &s.tr().to_uppercase(), None) + gap)
            .sum()
    };
    let detail: f32 = SpectrumDetail::ALL
        .iter()
        .map(|d| crate::chrome::chip_width(ui, &detail_chip_label(*d), None) + gap)
        .sum();
    let widest = [
        chips(&[
            &tr!("topbar-show-spectrum"),
            &tr!("topbar-peak-hold"),
            &tr!("topbar-snr-guide"),
            &tr!("topbar-sk-guide"),
        ]),
        chips(&["3D", &tr!("topbar-lines"), &tr!("topbar-solid")]),
        caption(&tr!("topbar-caption-flow")) + speeds(&Speed::SURFACE),
        caption(&tr!("topbar-caption-reaction")) + speeds(&Speed::ALL),
        speeds(&Speed::WATERFALL),
        caption(&tr!("topbar-caption-detail"))
            + detail
            + caption(&tr!("topbar-n-columns", n = 8192)),
    ]
    .into_iter()
    .fold(0.0f32, f32::max);
    // Never wider than a menu's body, which is capped at the screen and at 430
    // points whatever the screen (see `chrome::menu_popup`). The DISP menu
    // inlines these boxes, and a box priced past its body would be *clipped*
    // there rather than wrapped — on a phone, whose touch metrics make every
    // chip roomier, the detail row is exactly the row that would go over.
    // Taken from the screen rather than from `available_width`, which inside
    // an auto-sizing popup is the width the popup came out as last frame: a
    // box measured against that shrinks the popup, which shrinks the next
    // measurement, and it never grows back.
    // A popup of its own may be a little wider, so the waterfall's five speeds
    // fit one row in German too (431 pt); inlined in a menu it keeps the
    // menu's cap, and the speeds fall back to numbers there.
    // Why: HDZ 2026-11-11: "mach den Dialog etwas breiter und versuche die
    //      Geschwindigkeiten in einer Reihe zu bekommen".
    let most = if in_menu { 414.0 } else { 450.0 };
    let cap = (ui.ctx().content_rect().width() - 40.0).clamp(140.0, most);
    widest.min(cap)
}

/// The natural width of a row of chips inside a condensed box: each chip at
/// its label, with the box's row spacing between them.
fn chip_row_w<S: AsRef<str>>(ui: &egui::Ui, labels: &[S]) -> f32 {
    let chips: f32 = labels.iter().map(|l| crate::chrome::chip_width(ui, l.as_ref(), None)).sum();
    chips + MODULE_ROW_SPACING * (labels.len() - 1) as f32
}

/// A chip stretched `extra` points past its label — for the condensed boxes'
/// rows, whose chips split the row's slack evenly. At `extra` 0 it draws
/// exactly what [`crate::chrome::chip`] would.
pub(in crate::app) fn chip_stretched(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    extra: f32,
) -> egui::Response {
    let size = egui::vec2(
        crate::chrome::chip_width(ui, label, None) + extra,
        crate::chrome::chip_height(ui, None),
    );
    crate::chrome::chip_sized(ui, selected, label, size)
}

/// [`chip_stretched`] with an accent fill — the SAT and SCAN chips while their
/// background work runs.
fn accent_chip_stretched(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    fill: Color32,
    ink: Color32,
    extra: f32,
) -> egui::Response {
    let size = egui::vec2(
        crate::chrome::chip_width(ui, label, None) + extra,
        crate::chrome::chip_height(ui, None),
    );
    crate::chrome::chip_accent_sized(ui, selected, label, fill, ink, size)
}

/// Width the System box needs for its chips over the two rows: the
/// wider row plus the box's side margins. Measured against the live style
/// rather than fixed, because a touched layout pads every chip out past its
/// desktop width — see `the_condensed_system_box_fits_its_chips`.
fn system_rows_w(ui: &egui::Ui, has_amp: bool, windows: bool) -> f32 {
    chip_row_w(ui, &system_chip_labels_top())
        .max(chip_row_w(ui, &system_chips_bottom_row(has_amp, windows)))
        + 2.0 * crate::chrome::MODULE_MARGIN_X
}

/// Why a band chip is greyed out, in the operator's terms.
///
/// The answer is always the same shape — the band is outside what this radio
/// receives — but the *remedy* is not: a range typed on the Radio page is one
/// the operator can widen or clear, while one the device published is a fact
/// about the hardware. Issue #272 was the version of this with no message at
/// all, where a stale receive range left over from another interface greyed out
/// the one band above HF a transceiver had.
fn disabled_band_reason(band: Band, caps: Option<&DeviceCaps>, stated: bool) -> String {
    let ranges = caps
        .map(|c| sdroxide_types::format_freq_ranges(&c.freq_ranges_rx))
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "nothing".to_string());
    tr!(
        "topbar-band-outside-range",
        band = band.label(),
        ranges = ranges.to_string(),
        why = if stated {
            tr!("topbar-range-was-typed-settings-radio")
        } else {
            tr!("topbar-what-device-reports-about-itself")
        }
    )
}

/// Where a band chip tunes to when it is pressed, or `None` when pressing it is
/// an ordinary band change through the band stack.
///
/// In a digital mode a band button keeps the mode and jumps to where that mode
/// is worked in the band — its standard dial where the band has one, and the
/// band's default frequency where it has not, because a mode like RF Paint has
/// no conventions anywhere and any band should still be pickable in it. Outside
/// the digital modes a click is a normal band change.
///
/// APRS is the exception, and it is what issue #260 was. APRS is not worked
/// across a band, it is one channel per region — 144.800, 144.390, 145.175, and
/// the two on 70 cm — so there is no APRS on 20 m to jump to. Keeping the mode
/// and landing on the band's default frequency put the operator into FM packet
/// in the middle of an SSB band, hearing nothing, with the band button looking
/// broken next to a mode where it worked. A band APRS has no channel in is
/// therefore an ordinary band change, and the band stack brings back the mode
/// that band was last worked in — which is what leaving APRS ought to look
/// like. Selecting APRS again goes back to the channel, from the other
/// direction, in the engine.
fn band_chip_dial(mode: Mode, band: Band, std_hz: Option<f64>) -> Option<f64> {
    match std_hz {
        Some(hz) => Some(hz),
        // The bands APRS does have a channel in are covered by the arm above.
        None if mode.is_aprs() => None,
        None if mode.is_digital() => Some(band.default_entry().0),
        None => None,
    }
}

/// The dial after one press of the step row.
///
/// Normally exactly `step` from where the dial is — the buttons move by the
/// step they claim, never to a multiple of it. With `snap` (issue #422) the
/// press lands on the step's own grid instead: a dial left between two grid
/// points goes to the next one *in the direction pressed*, and from there every
/// press moves by exactly the step, so the tidy costs one press and never
/// interferes again. That is the rule the wheel and the keyboard already follow
/// ([`crate::input::step_on_grid`], issue #431).
///
/// The grid is the step, not a fixed kilohertz. Rounding every press to the
/// nearest kilohertz undid any step smaller than one — at 100 Hz a press up
/// went to 7 074 100 and the next rounded it straight back to 7 074 000 — and
/// rounding to the *nearest* moved the dial against the button whenever it sat
/// past the half-way point.
fn stepped_hz(cur: f64, step: f64, snap: bool) -> f64 {
    let hz =
        if snap { crate::input::step_on_grid(cur, step.signum(), step.abs()) } else { cur + step };
    hz.max(0.0)
}

/// The band grid and the tabbed mode grid: the body of the band/mode popup.
///
/// A free function taking the state it draws from, rather than a method, so a
/// test can lay the whole menu out on a phone-sized viewport without an app
/// around it — see `the_band_menu_fits_a_phone_screen`.
fn band_mode_menu(
    ui: &mut egui::Ui,
    mode: Mode,
    state: &RadioState,
    caps: Option<&DeviceCaps>,
    // Whether the receive range in force was typed on the Radio page rather
    // than published by the device — the two want different advice when a band
    // turns out to be unreachable, and only the caller knows which it is.
    ranges_stated: bool,
    // Passed in rather than read off the app, so the layout test above can
    // still build this menu without one. `None` is the normal state until the
    // solar window has been opened once, and colours nothing.
    conditions: Option<&sdroxide_solar::BandConditions>,
    daylight: bool,
    // Whether this station can transmit at all. Without it the mode chips
    // carry no TX/RX edge and the legend is left out: on a receiver nothing
    // transmits, and a menu of grey edges would only be noise.
    station_tx: bool,
    // The PROBES row: lit chips in, the clicked one out.
    probes: &mut ProbeRow,
    cmds: &mut Vec<Command>,
) {
    crate::chrome::menu_caption(ui, &tr!("topbar-band"));
    let digital = mode.is_digital();
    // A band the station's own band plan does not give this region gets no
    // button: 4 m is Region 1's alone and 1.25 m and 33 cm are the Americas',
    // and offering an operator a button that tunes outside their own
    // allocation — out of band, and with `tx_ham_only` set, straight into a
    // transmit lockout — would be offering them something their licence has
    // not got. GEN is the one bandless entry that stays: it is the absence of
    // a band.
    let shown: Vec<Band> =
        Band::ALL.into_iter().filter(|&b| b == Band::Gen || b.edges().is_some()).collect();
    // HF and VHF-and-up on rows of their own, every chip one width, so the
    // bands read as two tidy blocks rather than one ragged run. GEN has no
    // edges and lands at the end of the second.
    let (hf, vhf): (Vec<Band>, Vec<Band>) =
        shown.iter().partition(|b| b.edges().is_some_and(|(lo, _)| lo < 30e6));
    let band_w =
        shown.iter().map(|b| crate::chrome::chip_grid_min_width(ui, b.label())).fold(0.0, f32::max);
    let mut band_chip = |ui: &mut egui::Ui, b: Band, size: egui::Vec2| {
        let std_hz = if digital { digi_freq_for_band(mode, b) } else { None };
        let digi_hz = band_chip_dial(mode, b, std_hz);
        // A radio that publishes no tuning range keeps every band button:
        // `may_rx_span` reads an empty range list as "the driver didn't
        // say", and greying out the whole bar would be a worse guess than
        // offering a band the radio turns out not to reach. Any *overlap*
        // is enough — a receiver that reaches into the band without
        // reaching either end of it still has the band (issue #272).
        let enabled = caps.is_none_or(|c| b.edges().is_none_or(|(lo, hi)| c.may_rx_span(lo, hi)));
        let active = match std_hz {
            Some(hz) => (state.active_freq_hz() - hz).abs() < 500.0,
            None => state.band == b,
        };
        // The published forecast, where there is one. Colour only: the
        // chip still says what band it is, and a band nothing is published
        // about — 160 m, 60 m, and everything above 10 m — looks exactly
        // as it did before rather than being given a verdict it has not
        // got. The words, the source and the age are in the tooltip.
        let verdict = conditions.and_then(|c| c.for_band(b, daylight));
        let tint =
            verdict.map(sdroxide_solar::BandRating::of).and_then(crate::app::bands::rating_color);
        let resp = crate::chrome::chip_enabled_tinted(
            ui,
            enabled,
            active,
            b.label(),
            tint,
            std_hz.is_some(),
            Some(size),
        );
        let resp = match verdict {
            Some(v) => resp.on_hover_text(tr!(
                "topbar-band-forecast",
                band = b.label(),
                verdict = v.to_string(),
                time = if daylight { "day" } else { "night" }
            )),
            None => resp,
        };
        // A chip that cannot be pressed has to say why. A band greyed out
        // with no explanation is what issue #272 was: an HF-plus-6 m
        // transceiver whose receive range said HF, and one dead button with
        // nothing on screen naming the range or where it came from.
        let resp = if enabled {
            resp
        } else {
            resp.on_disabled_hover_text(disabled_band_reason(b, caps, ranges_stated))
        };
        if resp.clicked() {
            match digi_hz {
                Some(hz) => cmds.push(Command::SetVfo { vfo: state.active_vfo, hz }),
                None => cmds.push(Command::SetBand(b)),
            }
        }
    };
    for block in [&hf, &vhf] {
        crate::chrome::chip_grid(ui, block.len(), band_w, |ui, i, size| {
            band_chip(ui, block[i], size)
        });
    }
    ui.add_space(6.0);

    // MODE: one category at a time behind a row of tabs, rather than sixty
    // chips in one scrolled column (the menu was "very crowded" and picking
    // from it hard). The tab follows the mode in use, so the menu opens where
    // the operator is; a tab picked by hand stays until the mode changes.
    crate::chrome::menu_caption(ui, &tr!("topbar-mode"));
    let tab_id = mode_tab_id(ui.ctx());
    let mut tab = mode_tab_for(ui.ctx(), mode);
    // No room for an eighth tab on a phone: it would wrap onto one more row,
    // and the point of the tabs there is not having to scroll.
    let all = (crate::layout::tier(ui.ctx()) != crate::layout::Tier::Phone).then_some(ModeTab::All);
    crate::chrome::tab_bar(ui, |ui, bar| {
        for t in ModeTab::SORTED.into_iter().chain(all) {
            if bar.tab(ui, tab == t, t.caption()).clicked() {
                tab = t;
            }
        }
    });
    ui.ctx().data_mut(|d| {
        d.insert_temp(tab_id, (tab, mode));
        // Where All is not offered the choice made elsewhere stands.
        if all.is_some() {
            d.insert_temp(all_modes_id(), tab == ModeTab::All);
        }
    });
    ui.add_space(4.0);
    // One width for every chip in the tab, its widest label's, so the tab is
    // a block of equal columns. Per tab rather than over all of them: VOICE's
    // short labels then stand several more to a row than DOMINOEX would let
    // them, which on a phone is the difference between scrolling and not.
    // The edge bar takes a few points of it. The list of every mode has one
    // width per heading for the same reason.
    if tab == ModeTab::All {
        let mut shown: Vec<Mode> = Vec::new();
        for t in ModeTab::SORTED {
            digi_group_caption(ui, &t.caption());
            // A mode on two tabs has one chip here, under the first.
            let modes: Vec<Mode> = t
                .groups()
                .iter()
                .flat_map(|(_, modes)| modes.iter().copied())
                .filter(|m| !shown.contains(m))
                .collect();
            let w = mode_chips_width(ui, &modes);
            mode_chips(ui, &modes, w, mode, state, station_tx, cmds);
            shown.extend(modes);
        }
    } else {
        let w =
            tab.groups().iter().map(|(_, modes)| mode_chips_width(ui, modes)).fold(0.0, f32::max);
        for &(sub, modes) in tab.groups() {
            if let Some(sub) = sub {
                digi_group_caption(ui, &sub.caption());
            }
            mode_chips(ui, modes, w, mode, state, station_tx, cmds);
        }
    }
    if matches!(tab, ModeTab::Utility | ModeTab::All) {
        // Probes are windows, not modes: each decoder there sets its own
        // receiver up, so the chip opens the window and the window does
        // the rest. Here so that radiosondes are no longer only behind
        // the ISM window's header and weather satellites only behind the
        // SAT window's (HDZ: „Satelliten sind Sonden“).
        //
        // A wrapped row of chips that hug their labels rather than a grid:
        // WEATHER SATELLITES would set every column's width, and the five
        // would stand two to a row. Not being a grid also sets them apart
        // from the modes above, which is what they are.
        digi_group_caption(ui, &tr!("topbar-digi-probes"));
        ui.horizontal_wrapped(|ui| {
            for p in Probe::ALL {
                let lit = probes.lit.contains(&p);
                if crate::chrome::chip(ui, lit, p.label()).on_hover_text(p.hint()).clicked() {
                    probes.picked = Some(p);
                }
            }
        });
    }
    if station_tx {
        tx_legend(ui);
    }
}

/// The width the widest of these mode chips needs, SAM-MRC's among them where
/// SAM is.
fn mode_chips_width(ui: &egui::Ui, modes: &[Mode]) -> f32 {
    modes
        .iter()
        .map(|m| crate::chrome::chip_grid_min_width(ui, m.label()))
        .chain(
            modes
                .contains(&Mode::Sam)
                .then(|| crate::chrome::chip_grid_min_width(ui, &tr!("topbar-sam-mrc-chip"))),
        )
        .fold(0.0, f32::max)
        + 6.0
}

/// A run of mode chips in equal columns `w` wide.
fn mode_chips(
    ui: &mut egui::Ui,
    modes: &[Mode],
    w: f32,
    mode: Mode,
    state: &RadioState,
    station_tx: bool,
    cmds: &mut Vec<Command>,
) {
    // SAM-MRC stands right behind SAM as a chip of its own.
    let mrc_at = modes.iter().position(|m| *m == Mode::Sam).map(|p| p + 1);
    let n = modes.len() + usize::from(mrc_at.is_some());
    crate::chrome::chip_grid(ui, n, w, |ui, i, size| match mrc_at {
        Some(at) if i == at => sam_mrc_chip(ui, mode, state, size, station_tx, cmds),
        Some(at) if i > at => mode_chip(ui, modes[i - 1], mode, state, size, station_tx, cmds),
        _ => mode_chip(ui, modes[i], mode, state, size, station_tx, cmds),
    });
}

/// One mode chip of the MODE grid, with its TX/RX edge when the station
/// transmits at all.
///
/// Offered even where the mode cannot run, greyed out with the reason, so the
/// operator learns the mode exists and what it would take — HD Radio without
/// an nrsc5 on the station's machine (issue #488).
fn mode_chip(
    ui: &mut egui::Ui,
    m: Mode,
    cur: Mode,
    state: &RadioState,
    size: egui::Vec2,
    station_tx: bool,
    cmds: &mut Vec<Command>,
) {
    let why = state.mode_unavailable(m);
    let tx = station_tx.then(|| m.transmits());
    // SAM is lit as classic SAM only; with MRC on, SAM-MRC is.
    let mrc = sam_mrc_on(&state.rx[0]);
    let lit = cur == m && !(m == Mode::Sam && mrc);
    let resp = crate::chrome::chip_mode(ui, why.is_none(), lit, m.label(), size, tx);
    let resp = match why {
        Some(why) => resp.on_disabled_hover_text(why),
        None => late_mode_tip(resp, m),
    };
    if !resp.clicked() {
        return;
    }
    if m == Mode::Sam {
        // SAM is classic SAM, whatever SAM-MRC left in the mode's profile.
        set_sam(cur, false, cmds);
        return;
    }
    if cur == m && has_curtain(m) {
        // Clicked again: leave it. The curtain falls and the mode before it
        // comes back (see `frame::curtain_drop_id`).
        ui.ctx().data_mut(|d| d.insert_temp(crate::app::frame::curtain_drop_id(), true));
    } else {
        cmds.push(Command::SetMode { rx: RxId::Main, mode: m });
    }
}

/// SAM-MRC's chip in the MODE grid, behind SAM's: SAM with its sidebands
/// combined by maximal-ratio combining and the noise measured per sideband
/// taken out. A mode to the operator; to the engine SAM with a sideband mode,
/// so it needs no mode, protocol or profile of its own and shares SAM's
/// passband, AGC and band stack.
// Why: HDZ 2026-12-01: "die frage ist ob es gerechtwertig wäre sam-MRC im
//      hauptmenü also modus und nicht als filter zu verkaufen", "ja mach
//      schlanke lösung", "es nutzt sonst keiner, der das nicht kennt" — the
//      chip had sat in the NR picker's Filters row, greyed out in every mode
//      but SAM.
// Why one switch and no Grad: HDZ 2026-11-29: "je einfacher desto besser,
//      weil die leute klicken meist nur einen filter ein und aus"; 2026-12-01:
//      "mach doch das mrc nur an und aus, den grad brauchen wir doch nicht
//      mehr", "der mem specher kann weg".
fn sam_mrc_chip(
    ui: &mut egui::Ui,
    cur: Mode,
    state: &RadioState,
    size: egui::Vec2,
    station_tx: bool,
    cmds: &mut Vec<Command>,
) {
    let why = state.mode_unavailable(Mode::Sam);
    let tx = station_tx.then(|| Mode::Sam.transmits());
    let lit = sam_mrc_on(&state.rx[0]);
    let label = tr!("topbar-sam-mrc-chip");
    let resp = crate::chrome::chip_mode(ui, why.is_none(), lit, &label, size, tx);
    let resp = match why {
        Some(why) => resp.on_disabled_hover_text(why),
        None => late_tip(resp, || tr!("topbar-sam-mrc-hint")),
    };
    if resp.clicked() && !lit {
        set_sam(cur, true, cmds);
    }
}

/// Into SAM, classic or with MRC: the mode where it is not SAM yet, then the
/// sideband mode, which overrides whatever the mode's profile brought.
fn set_sam(cur: Mode, mrc: bool, cmds: &mut Vec<Command>) {
    use sdroxide_types::SamSideband as S;
    if cur != Mode::Sam {
        cmds.push(Command::SetMode { rx: RxId::Main, mode: Mode::Sam });
    }
    cmds.push(Command::SetSamSideband {
        rx: RxId::Main,
        sideband: if mrc { S::MrcNr } else { S::Both },
        tau_s: sdroxide_types::SAM_MRC_DEFAULT_TAU_S,
    });
}

/// The modes that bring their own panel down over the waterfall — the digi
/// engine's and the four wideband lanes — and so leave it again when their lit
/// chip is clicked a second time.
fn has_curtain(m: Mode) -> bool {
    m.is_digital() || matches!(m, Mode::Adsb | Mode::Vdl2 | Mode::Ais | Mode::Hfdl)
}

/// The key under the mode grid: the two edges and what they mean, drawn by the
/// same painter as the chips' own.
fn tx_legend(ui: &mut egui::Ui) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        for (tx, text) in
            [(true, tr!("topbar-mode-legend-tx")), (false, tr!("topbar-mode-legend-rx"))]
        {
            let (r, _) = ui.allocate_exact_size(egui::vec2(6.0, 14.0), egui::Sense::hover());
            crate::chrome::paint_tx_edge(ui.painter(), r, tx, true);
            ui.label(RichText::new(text).size(9.0).color(crate::theme::TEXT()));
            ui.add_space(6.0);
        }
    });
}

/// Where the MODE tab picked last is kept: with the mode it was picked under,
/// so a change of mode can take the tab back to where the mode is.
fn mode_tab_id(ctx: &egui::Context) -> egui::Id {
    crate::layout::salted_id(ctx, "band-menu-tab")
}

/// Whether the MODE section shows every mode at once. In egui's memory because
/// the menu is a free function; the app hands it in before drawing the menu and
/// takes it back into the view it saves ([`ViewState::all_modes`]).
///
/// [`ViewState::all_modes`]: crate::view::ViewState::all_modes
fn all_modes_id() -> egui::Id {
    egui::Id::new("band-menu-all-modes")
}

fn put_all_modes(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(all_modes_id(), on));
}

fn all_modes(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(all_modes_id())).unwrap_or(false)
}

/// The MODE tab to show: the one picked last, while the mode it was picked
/// under is still the one in use or the new one is on it too (AM on
/// Broadcast), and otherwise the tab `mode` lives in. The list of every mode
/// stays until another tab is picked.
fn mode_tab_for(ctx: &egui::Context, mode: Mode) -> ModeTab {
    if all_modes(ctx) && crate::layout::tier(ctx) != crate::layout::Tier::Phone {
        return ModeTab::All;
    }
    let id = mode_tab_id(ctx);
    match ctx.data(|d| d.get_temp::<(ModeTab, Mode)>(id)) {
        Some((t, m)) if t != ModeTab::All && (m == mode || t.has(mode)) => t,
        _ => ModeTab::of(mode),
    }
}

/// How long the pointer rests on a mode chip before its tooltip shows.
/// Longer than the general tooltip delay on purpose: these chips are pressed
/// many times a session, and a tooltip on every pass would cover the next
/// chip (HDZ 17.11.: tooltips on the modes, „wenigstens nach 3 sek“).
const MODE_TIP_DELAY_S: f32 = 3.0;

/// A mode chip's tooltip, once the pointer has rested on it for
/// [`MODE_TIP_DELAY_S`]. Asks for the one repaint that shows it, since a
/// resting pointer sends no events.
fn late_mode_tip(resp: egui::Response, m: Mode) -> egui::Response {
    late_tip(resp, || mode_tip(m))
}

/// [`late_mode_tip`] for any text: shown once the pointer has rested for
/// [`MODE_TIP_DELAY_S`].
fn late_tip(resp: egui::Response, text: impl FnOnce() -> String) -> egui::Response {
    if !resp.hovered() {
        return resp;
    }
    let still = resp.ctx.input(|i| i.pointer.time_since_last_movement());
    if still >= MODE_TIP_DELAY_S {
        resp.on_hover_text(text())
    } else {
        resp.ctx
            .request_repaint_after(std::time::Duration::from_secs_f32(MODE_TIP_DELAY_S - still));
        resp
    }
}

/// One line on what a mode is and where it is used. Exhaustive on purpose: a
/// mode added to [`Mode`] does not compile until it has its line.
fn mode_tip(m: Mode) -> String {
    match m {
        Mode::Lsb => tr!("mode-tip-lsb"),
        Mode::Usb => tr!("mode-tip-usb"),
        Mode::Cw => tr!("mode-tip-cw"),
        Mode::Am => tr!("mode-tip-am"),
        Mode::Sam => tr!("mode-tip-sam"),
        Mode::Nfm => tr!("mode-tip-nfm"),
        Mode::Wfm => tr!("mode-tip-wfm"),
        Mode::Drm => tr!("mode-tip-drm"),
        Mode::HdRadio => tr!("mode-tip-hdradio"),
        Mode::Digu => tr!("mode-tip-digu"),
        Mode::Digl => tr!("mode-tip-digl"),
        Mode::Dsb => tr!("mode-tip-dsb"),
        Mode::Isb => tr!("mode-tip-isb"),
        Mode::Spec => tr!("mode-tip-spec"),
        Mode::Psk => tr!("mode-tip-psk"),
        Mode::Rtty => tr!("mode-tip-rtty"),
        Mode::RttyFm => tr!("mode-tip-rttyfm"),
        Mode::Olivia => tr!("mode-tip-olivia"),
        Mode::Contestia => tr!("mode-tip-contestia"),
        Mode::Thor => tr!("mode-tip-thor"),
        Mode::DominoEx => tr!("mode-tip-dominoex"),
        Mode::Mfsk => tr!("mode-tip-mfsk"),
        Mode::Mt63 => tr!("mode-tip-mt63"),
        Mode::Fsq => tr!("mode-tip-fsq"),
        Mode::Jtty => tr!("mode-tip-jtty"),
        Mode::Hell => tr!("mode-tip-hell"),
        Mode::AtChat => tr!("mode-tip-atchat"),
        Mode::Rade => tr!("mode-tip-rade"),
        Mode::Ft8 => tr!("mode-tip-ft8"),
        Mode::Ft4 => tr!("mode-tip-ft4"),
        Mode::Ft2 => tr!("mode-tip-ft2"),
        Mode::Js8 => tr!("mode-tip-js8"),
        Mode::Wspr => tr!("mode-tip-wspr"),
        Mode::Pi4 => tr!("mode-tip-pi4"),
        Mode::Fst4 => tr!("mode-tip-fst4"),
        Mode::Q65 => tr!("mode-tip-q65"),
        Mode::Jt65 => tr!("mode-tip-jt65"),
        Mode::Jt9 => tr!("mode-tip-jt9"),
        Mode::Msk144 => tr!("mode-tip-msk144"),
        Mode::Fsk441 => tr!("mode-tip-fsk441"),
        Mode::Sstv => tr!("mode-tip-sstv"),
        Mode::SstvFm => tr!("mode-tip-sstvfm"),
        Mode::Rifp => tr!("mode-tip-rifp"),
        Mode::RfPaint => tr!("mode-tip-rfpaint"),
        Mode::Packet => tr!("mode-tip-packet"),
        Mode::PacketHf => tr!("mode-tip-packethf"),
        Mode::Aprs => tr!("mode-tip-aprs"),
        Mode::Mercury => tr!("mode-tip-mercury"),
        Mode::Data2g => tr!("mode-tip-data2g"),
        Mode::Adsb => tr!("mode-tip-adsb"),
        Mode::Vdl2 => tr!("mode-tip-vdl2"),
        Mode::Acars => tr!("mode-tip-acars"),
        Mode::Hfdl => tr!("mode-tip-hfdl"),
        Mode::Ais => tr!("mode-tip-ais"),
        Mode::Navtex => tr!("mode-tip-navtex"),
        Mode::Wefax => tr!("mode-tip-wefax"),
    }
}

/// The MODE section's tabs: every mode the menu offers, sorted by what the
/// operator is after (HDZ 17.11.: „mich nervt das Bedienchaos“). The groups
/// are a table here, not an order in [`Mode::ALL`] — that list is serialised,
/// and its order is the wire's, not the menu's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModeTab {
    /// Speech and Morse, analog and digital: the modes worked by ear.
    Voice,
    /// Broadcasts to listen to, and the spectrum-only view.
    Broadcast,
    /// Keyboard conversation: text in, text out, a QSO at typing speed.
    Keyboard,
    /// Structured weak-signal modes: fixed messages in timed slots.
    WeakSignal,
    Image,
    /// Packet, the TNC modems, and the raw data sidebands they ride on.
    Data,
    /// Services one listens to — aircraft, ships — and the PROBES windows.
    Utility,
    /// Every mode at once, under the other tabs' names as headings. Once
    /// picked it stays, whatever the mode ([`all_modes_id`]).
    All,
}

impl ModeTab {
    /// The tabs that sort the modes, which is every one but [`ModeTab::All`].
    const SORTED: [ModeTab; 7] = [
        ModeTab::Voice,
        ModeTab::Broadcast,
        ModeTab::Keyboard,
        ModeTab::WeakSignal,
        ModeTab::Image,
        ModeTab::Data,
        ModeTab::Utility,
    ];

    fn caption(self) -> String {
        match self {
            ModeTab::Voice => tr!("topbar-mode-tab-voice"),
            ModeTab::Broadcast => tr!("topbar-mode-tab-broadcast"),
            ModeTab::Keyboard => tr!("topbar-mode-tab-keyboard"),
            ModeTab::WeakSignal => tr!("topbar-mode-tab-weak"),
            ModeTab::Image => tr!("topbar-digi-image"),
            ModeTab::Data => tr!("topbar-digi-data"),
            ModeTab::Utility => tr!("topbar-mode-tab-utility"),
            ModeTab::All => tr!("topbar-mode-tab-all"),
        }
    }

    fn groups(self) -> ModeGroups {
        MODE_TABS.iter().find(|(t, _)| *t == self).map_or(&[], |(_, g)| *g)
    }

    /// Whether `m` has a chip on this tab.
    fn has(self, m: Mode) -> bool {
        self.groups().iter().any(|(_, modes)| modes.contains(&m))
    }

    /// The tab `m` belongs to, the first that has it — see
    /// `every_mode_is_in_a_tab`.
    fn of(m: Mode) -> ModeTab {
        MODE_TABS
            .iter()
            .find(|(_, groups)| groups.iter().any(|(_, modes)| modes.contains(&m)))
            .map_or(ModeTab::Voice, |(t, _)| *t)
    }
}

/// A small heading over part of a tab's chips.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SubGroup {
    Aviation,
    Sea,
}

impl SubGroup {
    fn caption(self) -> String {
        match self {
            SubGroup::Aviation => tr!("topbar-digi-aviation"),
            SubGroup::Sea => tr!("topbar-digi-sea"),
        }
    }
}

/// One tab's chips, in runs under an optional heading.
type ModeGroups = &'static [(Option<SubGroup>, &'static [Mode])];

/// Every mode of [`Mode::ALL`] is in one tab, and AM and SAM in two: they are
/// what most broadcasts are heard in as much as amateur voice modes (#1011).
/// See `every_mode_is_in_a_tab`.
const MODE_TABS: &[(ModeTab, ModeGroups)] = &[
    (
        ModeTab::Voice,
        &[(
            None,
            &[
                Mode::Lsb,
                Mode::Usb,
                Mode::Cw,
                Mode::Am,
                Mode::Sam,
                Mode::Nfm,
                Mode::Dsb,
                Mode::Isb,
                // FreeDV's digital voice: spoken into a microphone and heard
                // from a speaker, whatever it is on the air.
                Mode::Rade,
            ],
        )],
    ),
    // DRM and HD Radio are here rather than with the digital modes: they are
    // broadcasts to listen to, demodulators like WFM beside them, not modes
    // the digi engine works.
    (
        ModeTab::Broadcast,
        &[(None, &[Mode::Am, Mode::Sam, Mode::Wfm, Mode::Drm, Mode::HdRadio, Mode::Spec])],
    ),
    (
        ModeTab::Keyboard,
        &[(
            None,
            &[
                Mode::Psk,
                Mode::Rtty,
                Mode::RttyFm,
                Mode::Olivia,
                Mode::Contestia,
                Mode::Thor,
                Mode::DominoEx,
                Mode::Mfsk,
                Mode::Mt63,
                Mode::Fsq,
                Mode::Jtty,
                Mode::Hell,
                Mode::AtChat,
            ],
        )],
    ),
    (
        ModeTab::WeakSignal,
        &[(
            None,
            &[
                Mode::Ft8,
                Mode::Ft4,
                Mode::Ft2,
                Mode::Js8,
                Mode::Wspr,
                Mode::Pi4,
                Mode::Fst4,
                Mode::Q65,
                Mode::Jt65,
                Mode::Jt9,
                Mode::Msk144,
                Mode::Fsk441,
            ],
        )],
    ),
    (ModeTab::Image, &[(None, &[Mode::Sstv, Mode::SstvFm, Mode::Rifp, Mode::RfPaint])]),
    (
        ModeTab::Data,
        &[(
            None,
            &[
                // Lower sideband left, upper right, as on the waterfall and as
                // LSB and USB on the Voice tab.
                Mode::Digl,
                Mode::Digu,
                Mode::Packet,
                Mode::PacketHf,
                Mode::Aprs,
                Mode::Mercury,
                Mode::Data2g,
            ],
        )],
    ),
    // WEFAX and NAVTEX are here rather than with the amateur modes because
    // what they carry is the maritime weather and safety service (DWD
    // Pinneberg, the coast stations), not other amateurs.
    (
        ModeTab::Utility,
        &[
            (Some(SubGroup::Aviation), &[Mode::Adsb, Mode::Vdl2, Mode::Acars, Mode::Hfdl]),
            (Some(SubGroup::Sea), &[Mode::Ais, Mode::Navtex, Mode::Wefax]),
        ],
    ),
];

/// A heading inside a MODE tab: smaller and dimmer than the section captions.
fn digi_group_caption(ui: &mut egui::Ui, text: &str) {
    ui.add_space(1.0);
    ui.label(RichText::new(text).color(crate::theme::TEXT()).size(8.5));
}

/// The PROBES row of the Utility tab: windows rather than modes. The menu only says
/// which was picked; opening it is the caller's, who owns the windows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::app) enum Probe {
    Ism,
    Sondes,
    Sat,
    WxSat,
    Qo100,
}

impl Probe {
    pub(in crate::app) const ALL: [Probe; 5] =
        [Probe::Ism, Probe::Sondes, Probe::Sat, Probe::WxSat, Probe::Qo100];

    fn label(self) -> String {
        match self {
            Probe::Ism => tr!("topbar-chip-ism"),
            Probe::Sondes => tr!("ism-sonde-chip"),
            Probe::Sat => tr!("topbar-chip-sat"),
            Probe::WxSat => tr!("sat-wxsat"),
            Probe::Qo100 => "QO-100".to_string(),
        }
    }

    fn hint(self) -> String {
        match self {
            Probe::Ism => tr!("topbar-ism-band-devices-weather-sensors"),
            Probe::Sondes => tr!("ism-sonde-chip-hover"),
            Probe::Sat => tr!("topbar-satellite-doppler-tracking-qo-100"),
            Probe::WxSat => tr!("sat-wxsat-hint"),
            Probe::Qo100 => tr!("topbar-satellite-qo-100-beacon-calibration"),
        }
    }
}

/// What the PROBES row needs from its caller and gives back: which chips to
/// light, and which one was clicked this frame.
#[derive(Default)]
pub(in crate::app) struct ProbeRow {
    pub(in crate::app) lit: Vec<Probe>,
    pub(in crate::app) picked: Option<Probe>,
}

/// The VFO A/B selector chips. In the frequency box on a desktop, in the VFO
/// menu on a phone — one definition either way.
fn vfo_ab_chips(ui: &mut egui::Ui, active: Vfo, cmds: &mut Vec<Command>) {
    for (v, label) in [(Vfo::A, "A"), (Vfo::B, "B")] {
        if crate::chrome::chip(ui, active == v, RichText::new(label).size(15.0)).clicked() {
            cmds.push(Command::SelectVfo(v));
        }
    }
}

/// The sub receiver's mode, picked from the audio modes it can wear. Returns
/// the newly chosen mode, or `None` if the current one still stands.
///
/// Audio modes only. The digital modes are wired to the main receiver alone
/// (one decoder, one TX), and SPEC produces no audio at all — a sub receiver
/// you cannot hear is a trap, not a setting. DRM is left out for the first of
/// those reasons: it would decode, but its status, its service picker and its
/// constellation are all read off the main receiver, so a sub receiver in DRM
/// would cost a whole second decoder and show nothing.
///
/// A combo where a fixed-width row has to hold ten of them; a wrapped row of
/// chips in a menu, where a combo would open a second popup layer and clicking
/// it would count as "outside" and close the menu underneath it. One list
/// either way, so the two cannot come to disagree about what the sub can do.
fn sub_mode_picker(ui: &mut egui::Ui, cur: Mode, narrow: bool) -> Option<Mode> {
    const MODES: [Mode; 10] = [
        Mode::Lsb,
        Mode::Usb,
        Mode::Cw,
        Mode::Am,
        Mode::Sam,
        Mode::Nfm,
        Mode::Wfm,
        Mode::Digu,
        Mode::Digl,
        Mode::Dsb,
    ];
    let mut picked = None;
    if narrow {
        ui.horizontal_wrapped(|ui| {
            for m in MODES {
                if crate::chrome::chip(ui, cur == m, m.label()).clicked() {
                    picked = Some(m);
                }
            }
        });
    } else {
        ComboBox::from_id_salt("sub-mode").selected_text(cur.label()).width(74.0).show_styled(
            ui,
            |ui| {
                for m in MODES {
                    if ui.selectable_label(cur == m, m.label()).clicked() {
                        picked = Some(m);
                    }
                }
            },
        );
    }
    picked
}

/// How many digit columns the frequency readout needs: [`freq_display::DIGITS`]
/// normally, [`freq_display::DIGITS_EXT`] once anything puts a real digit in the
/// ten-GHz column. Three independent tells, any one of them enough:
///
/// * `range_reaches_10ghz` — the receiver's published receive range (already
///   shifted by the configured converter/LNB offset) reaches 10 GHz or past it.
/// * `converter_offset_hz` — a 3-cm / 10 GHz converter is configured (LNB LO
///   9750–10600 MHz, i.e. `|offset|` of about 9.75 GHz and up — a QO-100
///   station's is 9.75 GHz exactly, well short of 10 GHz), so the column is
///   there *before* the operator tunes up rather than appearing mid-digit. A
///   driver that publishes no ranges at all (SoapySDR makes that optional)
///   leaves the first tell blind, and this is what still earns that station
///   its column. The `9e9` cut clears every 3-cm converter and stays above
///   the next transverter down (13 cm, ~2.3 GHz).
/// * `active_freq_hz` — the dial is already up there, converter or not (a
///   wideband direct sampler, a paired panadapter).
///
/// Without the extra column the dial reading 10489.750 MHz has nowhere to put
/// its leading "1" and is silently shown as "0489.750.000".
fn readout_digit_count(
    range_reaches_10ghz: bool,
    converter_offset_hz: f64,
    active_freq_hz: f64,
) -> u32 {
    let earns_extra =
        range_reaches_10ghz || converter_offset_hz.abs() >= 9e9 || active_freq_hz >= 1e10;
    if earns_extra { freq_display::DIGITS_EXT } else { freq_display::DIGITS }
}

/// The diversity filter's settings in a radio's config: mode, rate, frozen.
/// `None` for an interface whose second receiver is kept apart.
fn div_settings(cfg: &sdroxide_types::RadioConfig) -> Option<(DiversityMode, f32, bool)> {
    match cfg.backend {
        sdroxide_types::Backend::Lime => {
            Some((cfg.lime.aux.mode, cfg.lime.aux.rate, cfg.lime.aux.frozen))
        }
        // RX2 borrowed by the RX1 radio carries the LimeSDR's own block
        // (`PlutoAuxConfig` is `LimeAuxConfig`); `caps.diversity` keeps the box
        // off screen unless that block's role is a second aerial (#525).
        sdroxide_types::Backend::Pluto => {
            Some((cfg.pluto.aux.mode, cfg.pluto.aux.rate, cfg.pluto.aux.frozen))
        }
        sdroxide_types::Backend::SdrPlay => {
            Some((cfg.sdrplay.duo.mode, cfg.sdrplay.duo.rate, cfg.sdrplay.duo.frozen))
        }
        // Fobos's own filter only exists on FobosPort::HfDual — every other
        // port has nothing to combine, and `caps.diversity` (set from that same
        // port choice) already keeps the box off screen for them, so no port
        // check is needed here too.
        sdroxide_types::Backend::Fobos => {
            Some((cfg.fobos.div_mode, cfg.fobos.div_rate, cfg.fobos.div_frozen))
        }
        // Every other interface with a second receiver keeps them apart.
        _ => None,
    }
}

/// Write one DIV control's value into a radio's config. False when there is
/// nothing to remember: no filter on this interface, or not a setting.
fn set_div_setting(cfg: &mut sdroxide_types::RadioConfig, element: &str, db: f64) -> bool {
    let (mode, rate, frozen) = match cfg.backend {
        sdroxide_types::Backend::Lime => {
            let a = &mut cfg.lime.aux;
            (&mut a.mode, &mut a.rate, &mut a.frozen)
        }
        sdroxide_types::Backend::Pluto => {
            let a = &mut cfg.pluto.aux;
            (&mut a.mode, &mut a.rate, &mut a.frozen)
        }
        sdroxide_types::Backend::SdrPlay => {
            let d = &mut cfg.sdrplay.duo;
            (&mut d.mode, &mut d.rate, &mut d.frozen)
        }
        sdroxide_types::Backend::Fobos => {
            (&mut cfg.fobos.div_mode, &mut cfg.fobos.div_rate, &mut cfg.fobos.div_frozen)
        }
        _ => return false,
    };
    match element {
        DIV_MODE_ELEMENT => {
            *mode = if db >= 0.5 { DiversityMode::Combine } else { DiversityMode::Cancel }
        }
        DIV_RATE_ELEMENT => *rate = db as f32,
        DIV_FREEZE_ELEMENT => *frozen = db >= 0.5,
        _ => return false,
    }
    true
}

/// How much longer the waterfall group's rails are than the style's own:
/// half again, so a level or a time is set without fiddling.
// Why: HDZ 2026-11-12: "die Regler müssen alle 50 % länger werden, damit sie
//      nicht so fummelig sind, Platz ist genug".
const WF_RAIL_STRETCH: f32 = 1.5;

/// One rail of the FFT popup's waterfall group: its label in a column
/// `label_w` wide, so every rail of the group starts and ends where the others
/// do; the rail with its readout, the wheel stepping it by `step`; and `after`
/// beside the readout.
fn wf_rail(
    ui: &mut egui::Ui,
    label_w: f32,
    label: &str,
    (value, range, step): (&mut f32, std::ops::RangeInclusive<f32>, f64),
    fmt: impl Fn(f64) -> String,
    hover: String,
    after: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    ui.horizontal(|ui| {
        let h = ui.spacing().interact_size.y;
        ui.allocate_ui_with_layout(
            egui::vec2(label_w, h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(label_w);
                ui.label(label);
            },
        );
        ui.spacing_mut().slider_width *= WF_RAIL_STRETCH;
        let r = crate::chrome::slider_readout(
            ui,
            value_field_w(ui, "-888 dB"),
            Slider::new(&mut *value, range.clone())
                .step_by(step)
                .show_value(true)
                .custom_formatter(|v, _| fmt(v)),
        );
        let r = crate::chrome::slider_wheel(r, value, range, step).on_hover_text(hover);
        after(ui);
        r
    })
    .inner
}

/// Beside a FLOOR or CEIL rail: how far FIT's level is shifted on that rail,
/// while FIT is on and the shift is a whole dB or more. Nothing otherwise, so
/// the row reads as it always did until the operator has moved a rail under
/// FIT.
fn fit_shift_readout(ui: &mut egui::Ui, fit_on: bool, shift_db: f32) {
    if fit_on && shift_db.abs() >= 0.5 {
        ui.weak(format!("FIT {shift_db:+.0} dB")).on_hover_text(tr!("topbar-fit-shift"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "constructs an app, which changes process-wide settings; run alone"]
    fn manual_gain_slider_is_inline_when_agc_is_off() {
        struct NullCtrl;
        impl sdroxide_types::RadioController for NullCtrl {
            fn send(&mut self, _: Command) {}
            fn poll_event(&mut self) -> Option<sdroxide_types::RadioEvent> {
                None
            }
        }
        let (ctx, input) = desktop_ctx();
        let mut app = SdroxideApp::new_tab(&ctx, None, None, Box::new(NullCtrl), 0, false);
        crate::theme::apply_metrics(&ctx, crate::layout::Tier::Desktop);
        app.state.rx[0].mode = Mode::Cw;
        app.state.rx[0].manual_gain_db = 37.0;
        for agc in [AgcMode::Med, AgcMode::Off] {
            app.state.rx[0].agc = agc;
            let mut out = ctx.run_ui(input.clone(), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                app.rx_controls(ui, &mut Vec::new(), false);
            });
            let position = |label: &str| {
                out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos),
                    _ => None,
                })
            };
            let label = position(&tr!("topbar-man"));
            let value = position("37");
            out.textures_delta.clear();
            if agc == AgcMode::Off {
                let label = label.expect("manual gain label");
                let value = value.expect("inline manual gain slider value");
                assert!(value.x > label.x && (value.y - label.y).abs() < 5.0);
            } else {
                assert!(label.is_none(), "manual gain is hidden while AGC is on");
            }
        }
    }

    #[test]
    #[ignore = "constructs an app, which changes process-wide settings; run alone"]
    fn hl2_rig_placement_stays_consistent_between_modes() {
        use sdroxide_types::{GainElement, HpsdrIoRxInput};
        struct NullCtrl;
        impl sdroxide_types::RadioController for NullCtrl {
            fn send(&mut self, _: Command) {}
            fn poll_event(&mut self) -> Option<sdroxide_types::RadioEvent> {
                None
            }
        }
        let (ctx, input) = desktop_ctx();
        let mut app = SdroxideApp::new_tab(&ctx, None, None, Box::new(NullCtrl), 0, false);
        crate::theme::apply_metrics(&ctx, crate::layout::Tier::Desktop);
        app.caps = Some(DeviceCaps {
            rx_channels: 1,
            tx_channels: 1,
            gains: vec![GainElement::db("LNA", Direction::Rx, -12.0, 48.0, 1.0)],
            antennas_rx: HpsdrIoRxInput::ALL.iter().map(|i| i.label().to_string()).collect(),
            ..Default::default()
        });
        app.state.pa_enable = Some(false);
        app.state.sample_rate = 384_000.0;
        app.state.antenna_rx = HpsdrIoRxInput::Radio.label().to_string();
        for avail in [1550.0, 1884.0] {
            let mut first_x = None;
            for mode in [Mode::Usb, Mode::Cw, Mode::Digu, Mode::Nfm] {
                app.state.rx[0].mode = mode;
                let mut out = ctx.run_ui(input.clone(), |ui| {
                    ui.set_max_width(avail);
                    ui.spacing_mut().item_spacing.x = 8.0;
                    app.desktop_strip(ui, &mut Vec::new());
                });
                let position = |label: &str| {
                    out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos),
                        _ => None,
                    })
                };
                let pa = position("PA").unwrap();
                let gain = position("Gain").unwrap();
                out.textures_delta.clear();
                assert!(pa.x > 300.0, "{avail} pt, {mode:?}: PA is at {pa:?}");
                let reference = *first_x.get_or_insert(pa.x);
                assert!(
                    (pa.x - reference).abs() < 80.0,
                    "{avail} pt, {mode:?}: PA moved from {reference} to {}",
                    pa.x
                );
                assert!(
                    pa.y > gain.y && pa.y - gain.y < 60.0,
                    "{avail} pt, {mode:?}: PA {pa:?}, Gain {gain:?}"
                );
                assert!(
                    gain.y >= crate::chrome::MODULE_TALL_H
                        && gain.y < 2.0 * crate::chrome::MODULE_TALL_H,
                    "{avail} pt, {mode:?}: RX is not on the second row: {gain:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "constructs an app, which changes process-wide settings; run alone"]
    fn hl2_rig_chips_stay_compact_and_switch_the_radio() {
        use sdroxide_types::HpsdrIoRxInput;
        struct NullCtrl;
        impl sdroxide_types::RadioController for NullCtrl {
            fn send(&mut self, _: Command) {}
            fn poll_event(&mut self) -> Option<sdroxide_types::RadioEvent> {
                None
            }
        }
        let (ctx, input) = desktop_ctx();
        let mut app = SdroxideApp::new_tab(&ctx, None, None, Box::new(NullCtrl), 0, false);
        crate::theme::apply_metrics(&ctx, crate::layout::Tier::Desktop);
        app.caps = Some(DeviceCaps {
            antennas_rx: HpsdrIoRxInput::ALL.iter().map(|i| i.label().to_string()).collect(),
            ..Default::default()
        });
        app.state.pa_enable = Some(false);
        let mut cmds = Vec::new();
        let mut width = None;
        let mut pa_at = None;
        let mut ant_at = None;
        for (antenna, label) in HpsdrIoRxInput::ALL.into_iter().zip(["ANT", "AuxRF", "AuxRF+PS"]) {
            app.state.antenna_rx = antenna.label().to_string();
            let mut out = ctx.run_ui(input.clone(), |ui| {
                let w = app.rig_rows_w(ui);
                assert!(w <= 110.0, "HL2 controls reserve {w} pt");
                assert_eq!(*width.get_or_insert(w), w, "socket selection resized the box");
                let drawn = ui.scope(|ui| {
                    ui.spacing_mut().item_spacing =
                        egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                    app.rig_controls(ui, &mut cmds, false);
                });
                assert!(drawn.response.rect.width() <= w, "controls overflow their reservation");
            });
            let mut labels = Vec::new();
            for shape in &out.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    let caption = text.galley.text();
                    labels.push(caption);
                    let at = text.pos + text.galley.rect.center().to_vec2();
                    if caption == "PA" {
                        pa_at = Some(at);
                    } else if caption == label {
                        ant_at = Some(at);
                    }
                }
            }
            assert_eq!(labels, [label, "PA"]);
            out.textures_delta.clear();
        }
        for (at, command) in [
            (pa_at.unwrap(), Command::SetPa(true)),
            (pa_at.unwrap(), Command::SetPa(false)),
            (
                ant_at.unwrap(),
                Command::SetAntenna {
                    dir: Direction::Rx,
                    name: HpsdrIoRxInput::Radio.label().into(),
                },
            ),
        ] {
            cmds.clear();
            for pressed in [true, false] {
                let events = vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ];
                ctx.run_ui(egui::RawInput { events, ..input.clone() }, |ui| {
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing =
                            egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                        app.rig_controls(ui, &mut cmds, false);
                    });
                })
                .drop_without_applying_deltas();
            }
            assert_eq!(cmds, [command]);
        }
        assert_eq!(app.state.pa_enable, Some(false));
        assert_eq!(app.state.antenna_rx, HpsdrIoRxInput::Radio.label());
    }

    #[test]
    fn the_sdrplay_rate_chip_names_every_rate_exactly() {
        use sdroxide_types::SdrPlayConfig;
        assert_eq!(sdrplay_rate_label(2_000_000.0), "SR 2M");
        assert_eq!(sdrplay_rate_label(10_000_000.0), "SR 10M");
        assert_eq!(sdrplay_rate_label(250_000.0), "SR 250k");
        assert_eq!(sdrplay_rate_label(62_500.0), "SR 62.5k");
        // Every rung of both ladders gets a label of its own.
        for rates in [&SdrPlayConfig::SAMPLE_RATES[..], &SdrPlayConfig::DUAL_SAMPLE_RATES[..]] {
            let mut seen: Vec<String> = rates.iter().map(|&r| sdrplay_rate_label(r)).collect();
            seen.dedup();
            assert_eq!(seen.len(), rates.len());
        }
    }

    #[test]
    fn a_custom_preset_is_a_usable_passband() {
        // Edges typed the wrong way round are swapped.
        assert_eq!(preset_shape(Mode::Usb, 2800.0, 200.0), (200.0, 2800.0));
        // Too narrow opens to the grips' floor.
        let (lo, hi) = preset_shape(Mode::Usb, 1000.0, 1010.0);
        assert_eq!((lo, hi), (1000.0, 1000.0 + crate::input::MIN_FILTER_HZ));
        // AM is a channel about the carrier: the wider edge sets both.
        assert_eq!(preset_shape(Mode::Am, -2000.0, 4500.0), (-4500.0, 4500.0));
    }

    use super::*;

    /// An RX-888's bar carries the stages that act on the band it reports: ATT
    /// and VGA with the range chip on HF, the tuner gain with its AUTO on VHF,
    /// and HF's set while no band has been reported.
    // Why: HDZ 2026-11-15: „wenn der Modus umschaltet, dann muss ein anderer
    //      Regler ins Bedienpanel“
    #[test]
    fn an_rx888s_bar_carries_the_stages_of_its_band() {
        use sdroxide_types::Rx888Config as R;
        let stages = [R::VGA_ELEMENT, R::ATT_ELEMENT, R::TUNER_GAIN_ELEMENT];
        let carried =
            |p: Rx888Panel| stages.into_iter().filter(|n| p.carries(n)).collect::<Vec<_>>();

        let hf = Rx888Panel::for_band(Some(false));
        assert_eq!(carried(hf), [R::VGA_ELEMENT, R::ATT_ELEMENT]);
        assert_eq!(hf.chip(), FrontChip::RX888_VGA_RANGE);

        let vhf = Rx888Panel::for_band(Some(true));
        assert_eq!(carried(vhf), [R::TUNER_GAIN_ELEMENT]);
        assert_eq!(vhf.chip().element, R::TUNER_AGC_ELEMENT);

        assert_eq!(Rx888Panel::for_band(None), hf, "no band reported: today's HF controls");

        // The one rail VHF leaves is named as a stage of a three-stage front
        // end, not as the generic "Gain" of a receiver that has only one.
        assert_eq!(gain_label(R::TUNER_GAIN_ELEMENT, 3), "RF");
    }

    /// Proves: I/Q at a low rate (a sound card at 24 kHz) can be recorded; only
    /// a demod-audio radio cannot, whatever its rate.
    #[test]
    fn iq_recording_follows_the_audio_mode_not_the_rate() {
        let iq = sdroxide_types::DeviceCaps::default();
        let audio = sdroxide_types::DeviceCaps { audio_mode: true, ..Default::default() };
        assert!(records_iq(Some(&iq), 24_000.0));
        assert!(!records_iq(Some(&audio), 192_000.0));
        assert!(records_iq(None, 2_400_000.0));
        assert!(!records_iq(None, 48_000.0));
    }

    /// The real-world bug this exists to catch: minutes and seconds computed
    /// from two different roundings of the same elapsed time disagreed —
    /// live, that showed as the minute digit jumping a full minute early, at
    /// :30 into the true minute (`round(secs/60.0)` ticks over there),
    /// rather than at its top, while the independently-truncated seconds
    /// field went on counting from underneath it (true 2:56 shown as 3:56).
    ///
    /// `rate_hz = 131_072.0` makes `mb` land on whole seconds exactly
    /// (`mb * 2^20 bytes / (131_072 Hz * 8 bytes/frame) == mb` seconds), so
    /// each case below can just say what second it means directly.
    #[test]
    fn recording_caption_minutes_and_seconds_agree() {
        const RATE: f64 = 131_072.0;
        assert_eq!(iq_recording_caption(0, RATE), "0 MB · 0:00");
        // The exact glitch reported live: 176 true seconds must read 2:56,
        // never 3:56 (the old `{:.0}` rounding of 176.0/60.0 = 2.93 up to 3).
        assert_eq!(iq_recording_caption(176, RATE), "176 MB · 2:56");
        // Just short of and at the real :30-early rollover point (90s takes
        // secs/60.0 to exactly 1.5, which `{:.0}` rounds up to "2").
        assert_eq!(iq_recording_caption(89, RATE), "89 MB · 1:29");
        assert_eq!(iq_recording_caption(90, RATE), "90 MB · 1:30");
        // The minute must only roll at the top of the minute, not before.
        assert_eq!(iq_recording_caption(119, RATE), "119 MB · 1:59");
        assert_eq!(iq_recording_caption(120, RATE), "120 MB · 2:00");
    }

    /// The auto-stop deadline fires once, only while recording, and only at or
    /// after `stop_at` — and it is dropped (not fired) the moment the
    /// recording stops some other way, so a manual stop or an engine-side
    /// error never prompts a second `SetRecording(false)`.
    #[test]
    fn rec_timer_fires_once_and_only_while_recording() {
        // No deadline armed: nothing to keep, nothing to fire.
        assert_eq!(rec_timer_tick(1000, None, true), (None, false));
        // Armed and still running: kept, not fired before its time.
        assert_eq!(rec_timer_tick(1000, Some(1060), true), (Some(1060), false));
        // At and after the deadline, while recording: fired, and cleared.
        assert_eq!(rec_timer_tick(1060, Some(1060), true), (None, true));
        assert_eq!(rec_timer_tick(2000, Some(1060), true), (None, true));
        // The recording stopped first: the deadline is cleared with no fire,
        // so an armed stop can never kill a later recording it was not set
        // for.
        assert_eq!(rec_timer_tick(2000, Some(1060), false), (None, false));
    }

    /// A quick clip armed while idle waits for its recording to come up,
    /// then arms a full span from that frame; a start that never takes is
    /// dropped at the timeout rather than waited on forever.
    #[test]
    fn rec_clip_waits_for_the_recording_to_start() {
        // Idle: the request is carried, with nothing armed yet.
        assert_eq!(rec_clip_tick(100, Some((100, 30)), false), (Some((100, 30)), None));
        // Still not up, inside the timeout: still carried.
        assert_eq!(rec_clip_tick(102, Some((100, 30)), false), (Some((100, 30)), None));
        // The recorder came up: a full span is armed from now and the request
        // is spent, so the deadline rides the ordinary timer from here.
        let (ask, arm) = rec_clip_tick(103, Some((100, 30)), true);
        assert_eq!((ask, arm), (None, Some((133, 30))));
        assert_eq!(rec_timer_tick(103, arm.map(|(at, _)| at), true), (Some(133), false));
        assert_eq!(rec_timer_tick(133, arm.map(|(at, _)| at), true), (None, true));
        // A start that never takes is given up on at the timeout.
        assert_eq!(rec_clip_tick(103, Some((100, 30)), false), (None, None));
        // No request, nothing to do, running or not.
        assert_eq!(rec_clip_tick(100, None, true), (None, None));
        assert_eq!(rec_clip_tick(100, None, false), (None, None));

        // The chip labels are the seconds and the whole minute.
        assert_eq!(clip_label(30), "30 s");
        assert_eq!(clip_label(60), "1 min");
    }

    /// The silence auto-split starts a file on a signal, closes it after the
    /// armed hold of silence, and never touches a manual recording while off.
    #[test]
    fn rec_gate_splits_on_the_squelch() {
        let off = RecGate::default();
        // Off is inert, whatever the signal and the recording do.
        assert_eq!(rec_gate_tick(100, None, false, true, off), (off, false, false));
        assert_eq!(rec_gate_tick(100, None, true, false, off), (off, false, false));

        // A signal opens a file when none is running, and asks only once while
        // the start is still taking.
        let (st, start, stop) = rec_gate_tick(100, Some(3), false, true, off);
        assert!(start && !stop);
        assert_eq!(st.start_pending, Some(100));
        let (st, start, stop) = rec_gate_tick(101, Some(3), true, true, st);
        assert!(!start && !stop, "a start already asked for is not asked again");
        assert_eq!(st.start_pending, None);

        // Silence while recording marks the run, then closes it at the hold.
        let (st, start, stop) = rec_gate_tick(200, Some(3), true, false, st);
        assert!(!start && !stop);
        assert_eq!(st.silent_since, Some(200));
        let (st2, _, stop) = rec_gate_tick(202, Some(3), true, false, st);
        assert!(!stop);
        assert_eq!(st2.silent_since, Some(200));
        let (st3, _, stop) = rec_gate_tick(203, Some(3), true, false, st2);
        assert!(stop);
        // The stop is marked as ours, which is the whole of the next test.
        assert!(st3.stop_asked);
        assert_eq!(st3.silent_since, None);

        // A signal returning mid-run cancels it.
        let (st4, _, _) = rec_gate_tick(201, Some(3), true, true, st);
        assert_eq!(st4.silent_since, None);

        // A manual stop while a signal is present holds off until the band goes
        // quiet, rather than being undone on the next frame.
        let manual = RecGate { was_recording: true, ..RecGate::default() };
        let (held, start, stop) = rec_gate_tick(300, Some(3), false, true, manual);
        assert!(!start && !stop && held.hold_off);
        let (rearmed, _, _) = rec_gate_tick(301, Some(3), false, false, held);
        assert_eq!(rearmed, RecGate::default(), "quiet re-arms the gate");

        // A start that never takes is not re-asked every frame, and then holds
        // off too.
        let pending = RecGate { start_pending: Some(100), ..RecGate::default() };
        let (waiting, start, _) = rec_gate_tick(101, Some(3), false, true, pending);
        assert!(!start);
        let (gaveup, start, _) = rec_gate_tick(104, Some(3), false, true, waiting);
        assert!(!start && gaveup.hold_off);

        // Silence with nothing recording is a quiet band, not a run.
        assert_eq!(rec_gate_tick(100, Some(3), false, false, off), (off, false, false));
    }

    /// The gate closes a file on its own, and the next transmission must not be
    /// read as the operator having stopped that one by hand.
    ///
    /// The reported sequence: a 3 s hold ends a file, a second transmission is
    /// already up when the recorder finishes closing the first, and that
    /// transmission is then dropped — the gate holds off on a stop it ordered
    /// itself. Two frames of the stop in flight are the awkward part, so they
    /// are walked one at a time rather than jumped.
    #[test]
    fn the_gates_own_stop_does_not_hold_off_the_next_transmission() {
        // Recording, silent for the length of the hold: the gate asks to stop
        // and says so.
        let running =
            RecGate { silent_since: Some(200), was_recording: true, ..RecGate::default() };
        let (asked, start, stop) = rec_gate_tick(203, Some(3), true, false, running);
        assert!(stop && !start);
        assert!(asked.stop_asked, "the gate marks the stop as its own");

        // The recorder has not answered yet and a new signal is up. The stop is
        // still in flight, so the gate waits rather than reading it as manual,
        // and asks for no second stop.
        let (waiting, start, stop) = rec_gate_tick(204, Some(3), true, true, asked);
        assert!(!start && !stop, "the stop in flight is not re-asked");
        assert!(waiting.stop_asked && waiting.was_recording);

        // The recording is now seen to be gone while the signal is still up.
        // This is the frame the old code mistook for a manual stop: it must
        // start the new file instead of holding off.
        let (next, start, stop) = rec_gate_tick(205, Some(3), false, true, waiting);
        assert!(start && !stop, "the next transmission is recorded, not held off");
        assert!(!next.hold_off, "the gate's own stop never sets hold_off");
    }

    /// Turning the gate **off** stops following the squelch and nothing else:
    /// a "stop after" timer already running belongs to the operator and is left
    /// counting down.
    ///
    /// The reported sequence: a timer was armed, Auto-record was then armed and
    /// disarmed to try it, and the timer was gone — a click on "off" silently
    /// dropped a deadline that had been set and could be seen ticking. Arming
    /// the gate is what disarms the timer; disarming it is not arming the timer.
    #[test]
    fn disarming_the_gate_leaves_a_running_stop_after_alone() {
        for hold in [2, 3, 5, 10] {
            assert!(
                gate_arm_clears_stop_after(Some(hold)),
                "arming the gate on a {hold} s hold disarms the timer"
            );
        }
        assert!(
            !gate_arm_clears_stop_after(None),
            "clicking off must leave a running stop-after timer and clip in place"
        );
    }

    /// The REC chip's recording fill breathes: the top of the breath is the
    /// plain alert red — so the brightest instant matches every other alert in
    /// the program — the rest of the cycle is dimmer, and it never goes
    /// brighter than the alert.
    #[test]
    fn the_recording_fill_breathes_the_alert_red() {
        let full = crate::theme::ALERT();
        assert_eq!(rec_chip_fill(0.4), full, "the peak is the plain alert red");
        let dim = rec_chip_fill(1.2);
        assert_ne!(dim, full, "the trough is dimmer");
        assert!(
            dim.r() <= full.r() && dim.g() <= full.g() && dim.b() <= full.b(),
            "the breath never goes brighter than the alert red: {dim:?} vs {full:?}"
        );
    }

    /// Walk a chip through a sequence of pointer edges, collecting the PTT
    /// commands it asks for. `(down, touch, click)` per edge, as
    /// [`PttPress::on_pointer`] takes them.
    fn drive(edges: &[(bool, bool, bool)]) -> (PttPress, Vec<bool>) {
        let mut state = PttPress::default();
        let mut cmds = Vec::new();
        for &(down, touch, click) in edges {
            let (next, cmd) = state.on_pointer(down, touch, click);
            state = next;
            cmds.extend(cmd);
        }
        (state, cmds)
    }

    /// The rule the hold exists for, and the one thing that may not change:
    /// letting go of a finger always drops the transmitter. Not "usually" and
    /// not "unless it was quick" — a tap on a phone is a click by egui's
    /// reckoning too, and if that latched, the mis-tap this chip is guarded
    /// against would leave a radio transmitting into a pocket.
    #[test]
    fn a_finger_never_latches_the_transmitter() {
        // A tap: press and release, both inside egui's click window.
        let (state, cmds) = drive(&[(true, true, false), (false, true, true)]);
        assert_eq!(cmds, vec![true, false], "a tap keys and unkeys");
        assert_eq!(state, PttPress::Idle);
        assert!(!state.keying());

        // And a hold, which is what it is meant to be used as.
        let (state, cmds) = drive(&[(true, true, false), (false, false, false)]);
        assert_eq!(cmds, vec![true, false]);
        assert_eq!(state, PttPress::Idle);
    }

    /// A mouse gets the desktop chip's latch back: click on, click off. The
    /// second press is what ends the over — its release owes nothing, or it
    /// would unkey an over the operator had already started again.
    #[test]
    fn a_mouse_click_latches_and_the_next_press_lets_go() {
        let mut state = PttPress::default();
        let mut cmds = Vec::new();
        for &(down, click) in &[(true, false), (false, true), (true, false), (false, true)] {
            let (next, cmd) = state.on_pointer(down, false, click);
            state = next;
            cmds.extend(cmd);
        }
        assert_eq!(cmds, vec![true, false], "keyed on the first click, dropped on the second");
        assert_eq!(state, PttPress::Idle);

        // Mid-latch it is keying with nothing pressing it — which is what the
        // window-close backstop reads, and what the edge test must not mistake
        // for a pointer still being down.
        let (mid, _) = drive(&[(true, false, false), (false, false, true)]);
        assert_eq!(mid, PttPress::Latched);
        assert!(mid.keying() && !mid.pressed());
    }

    /// A hold outlasts egui's context-menu gesture. The finger is still on
    /// the chip, so the over is still on the air — the widget losing the press
    /// to a gesture nothing here uses may not be read as the finger lifting.
    #[test]
    fn a_long_touch_does_not_cut_the_over() {
        let (state, _) = drive(&[(true, true, false)]);
        assert_eq!(state, PttPress::Keying { touch: true });
        // The long-press frame: egui has taken the press off the widget, but
        // the button is still down.
        assert!(state.still_down(false, true), "the finger has not lifted");
        // And when it really does lift, both agree and the over ends.
        assert!(!state.still_down(false, false));

        // Never the other way round: a pointer pressed elsewhere while this
        // chip is idle or latched must not start or extend an over here.
        for idle in [PttPress::Idle, PttPress::Latched] {
            assert!(!idle.still_down(false, true), "{idle:?}");
        }
    }

    /// Push-to-talk still works with a mouse, and that is the case a latch
    /// must not steal: a press held past egui's click window is no longer a
    /// click, so the release ends the over instead of leaving it on the air.
    /// Same for a press dragged off the chip, which is how an accidental one
    /// is taken back.
    #[test]
    fn a_mouse_press_held_or_dragged_away_ends_the_over() {
        for release in [(false, false, false), (false, true, false)] {
            let (state, cmds) = drive(&[(true, false, false), release]);
            assert_eq!(cmds, vec![true, false], "{release:?}");
            assert_eq!(state, PttPress::Idle);
        }
    }

    /// Share Tech Mono advances 0.540 em and Chakra's " Hz" 1.392 em, so the
    /// readout costs 7.438 pt of width per point of digit size. Measured from
    /// the shipped fonts; the assertions below are what that buys at each of
    /// the viewport widths the tiers were drawn for.
    fn shipped() -> ReadoutFit {
        ReadoutFit { per_pt: 10.0 * 0.540 + 3.0 * 0.540 + 0.3 * 1.392, h_per_pt: 1.0, gaps: 13.0 }
    }

    #[test]
    fn fitting_a_size_and_measuring_it_back_agree() {
        let f = shipped();
        for size in [22.0f32, 25.0, 30.0, 34.0, 40.0] {
            let round_trip = f.fit(f.width(size));
            assert!((round_trip - size).abs() < 1e-3, "fit(width({size})) came back {round_trip}");
        }
    }

    #[test]
    fn the_desktop_readout_keeps_its_design_width() {
        // The box the desktop has always drawn: 512.5 pt wide overall.
        let f = shipped();
        let readout = f.width(crate::widgets::freq_display::DIGIT_SIZE);
        assert!((readout - 310.5).abs() < 0.5, "readout measured {readout}");
        let box_w = 8.0 + AB_W + 10.0 + readout + 12.0 + RIGHT_W + 8.0;
        assert!((box_w - 512.5).abs() < 0.5, "box measured {box_w}");
    }

    /// "20m \u{b7} USB" at 14 pt Chakra with a touched layout's chip padding.
    /// `freq_module` measures this rather than assuming [`RIGHT_W`], because it
    /// runs past that column's design width — which is what used to push the
    /// S-meter onto a row of its own on a tablet in portrait.
    const TOUCH_BAND_CHIP_W: f32 = 101.0;

    /// The digit size `freq_module` settles on for a `viewport` this wide, and
    /// the width of the box it builds around it.
    fn tablet_box(f: &ReadoutFit, viewport: f32) -> (f32, f32) {
        // Less the top panel's 8+8 and angled_frame's 10+10.
        let content = viewport - 36.0;
        let right_w = RIGHT_W.max(TOUCH_BAND_CHIP_W);
        let overhead = AB_W + right_w + 38.0;
        let size = f.fit(content - overhead - (SMETER_W + 12.0)).clamp(MIN_DIGIT, 40.0);
        (size, 8.0 + AB_W + 10.0 + f.width(size) + 12.0 + right_w + 8.0)
    }

    #[test]
    fn a_tablet_in_portrait_fits_the_readout_beside_the_smeter() {
        let f = shipped();
        let content = 768.0 - 36.0;
        let (size, box_w) = tablet_box(&f, 768.0);
        assert!((MIN_DIGIT..=40.0).contains(&size), "size {size} left its range");
        // Both boxes and the gap between them stay inside the row.
        assert!(box_w + 8.0 + SMETER_W <= content, "{box_w} + meter overflowed {content}");
    }

    #[test]
    fn a_landscape_tablet_gets_the_full_size_digits() {
        let f = shipped();
        let (size, box_w) = tablet_box(&f, 1024.0);
        assert_eq!(size, 40.0, "a 1024 pt tablet has room for the design size");
        assert!(box_w + 8.0 + SMETER_W <= 1024.0 - 36.0, "{box_w} + meter overflowed");
    }

    /// The needle's radius is set by the box *width* (its arc is a chord
    /// across it), so the arc gets taller as the box gets wider. A meter
    /// stretched across a phone would draw the ends of its scale below its own
    /// box; holding the aspect is what stops that.
    #[test]
    fn the_phone_smeter_keeps_its_scale_inside_its_box() {
        // The arc hangs from `13·k` below the top of the box (smeter.rs).
        let k = (PHONE_SMETER_H / 72.0).clamp(0.55, 2.0);
        let room = PHONE_SMETER_H - 13.0 * k;
        let half: f32 = 31.0_f32.to_radians();
        for w in [PHONE_SMETER_MIN_W, 150.0, PHONE_SMETER_MAX_W] {
            let rad = ((w - 14.0) / (2.0 * half.sin())).max(24.0);
            // How far the arc drops from its ends to its centre.
            let extent = rad * (1.0 - half.cos());
            assert!(extent <= room, "a {w} pt wide arc spans {extent} of {room} pt");
        }
    }

    /// Every menu chip the phone strip can carry, measured from the touched
    /// layout it is laid out with: the label at 14.5 pt Chakra in a chip padded
    /// 13 pt a side, so "TX" fills a 43 pt chip and "DISP" — the widest — a 57
    /// pt one. The PTT, at 15 pt and with its label's own spaces for padding,
    /// comes out 59; the band/mode chip runs to [`TOUCH_BAND_CHIP_W`].
    const P_MENU: [(&str, f32, f32); 6] = [
        ("RX", 44.1, 18.1),
        ("VFO", 52.8, 26.8),
        ("SUB", 54.1, 28.1),
        ("TX", 42.9, 16.9),
        ("DISP", 57.1, 31.1),
        ("SYS", 51.4, 25.4),
    ];
    const P_PTT_W: f32 = 59.2;
    const P_TEXT: f32 = 14.5;
    /// Every gap on the strip: the `item_spacing` [`SdroxideApp::top_bar`] sets
    /// for itself, not the style's own.
    const P_GAP: f32 = 8.0;
    /// The active-VFO tag at 13 pt — the same figure the short strip is
    /// measured with.
    const P_TAG_W: f32 = 9.0;

    /// The menu chips a rig in this state carries: what each measures, and the
    /// widest label's text width.
    fn p_menu(tx: bool, sub: bool) -> (Vec<f32>, f32) {
        let keep = |l: &str| match l {
            "SUB" => sub,
            "TX" => tx,
            _ => true,
        };
        let menu = P_MENU.iter().filter(|(l, ..)| keep(l)).map(|&(_, w, _)| w).collect();
        let text =
            P_MENU.iter().filter(|(l, ..)| keep(l)).map(|&(_, _, t)| t).fold(0.0f32, f32::max);
        (menu, text)
    }

    /// The whole phone strip as it lays itself out on a `viewport` this wide:
    /// what [`SdroxideApp::freq_module_compact`] decides about the readout and
    /// the band/mode chip, and what [`plan_phone_tail`] then makes of the row
    /// that is left — all of it in plain numbers, measured off the constants
    /// above rather than a live style.
    struct PhoneStrip {
        /// Content width of the strip: the viewport less the panel margins.
        content: f32,
        /// Was the band/mode chip kept in the frequency box?
        band_mode_shown: bool,
        tail: PhoneTail,
        /// Rows the whole strip takes, the frequency box's included.
        rows: usize,
        /// What the meter's row carries: the frequency box where it shares one
        /// with it, then the meter and the chips that stay beside it.
        meter_row: f32,
    }

    fn a_phone_strip(viewport: f32, tx: bool, sub: bool) -> PhoneStrip {
        let f = shipped();
        // Less the top panel's 8+8 and angled_frame's 10+10.
        let content = viewport - 36.0;
        // `freq_module_compact`, in the order it decides things.
        let fixed = 16.0 + P_TAG_W + 6.0;
        let with_chip = f.fit(content - fixed - 8.0 - TOUCH_BAND_CHIP_W).min(PHONE_DIGIT_MAX);
        let band_mode_shown = with_chip >= MIN_DIGIT;
        let size = if band_mode_shown {
            with_chip
        } else {
            f.fit(content - fixed).clamp(MIN_DIGIT, PHONE_DIGIT_MAX)
        };
        let box_w =
            fixed + f.width(size) + if band_mode_shown { 8.0 + TOUCH_BAND_CHIP_W } else { 0.0 };

        let (menu, text_w) = p_menu(tx, sub);
        let mut lead = (0usize, 0.0f32);
        if !band_mode_shown {
            lead = (1, TOUCH_BAND_CHIP_W + P_GAP);
        }
        if tx {
            lead = (lead.0 + 1, lead.1 + P_PTT_W + P_GAP);
        }
        let chips = PhoneChips { lead, menu: &menu, text_w, text_size: P_TEXT };
        // The wrapping layout puts the meter after the box, with a gap.
        let left = content - box_w - P_GAP;
        let tail = plan_phone_tail(content, left, &chips, P_GAP);

        // The meter shares the frequency box's row exactly when the plan gave
        // it more than what a fresh row would have left it.
        let shares = tail.meter_w + lead.1 + 6.0 <= left;
        let lead_w = lead.1 + lead.0 as f32 * tail.lead_extra;
        PhoneStrip {
            content,
            band_mode_shown,
            tail,
            rows: 1 + usize::from(!shares) + usize::from(tail.grid.is_some()),
            meter_row: if shares { box_w + P_GAP } else { 0.0 } + tail.meter_w + lead_w,
        }
    }

    /// The point of the plan: on every phone the tier dresses, the menu
    /// buttons are *one* row — never four of them across and a fifth alone
    /// under them, which costs the waterfall a whole row of height to show one
    /// button and leaves the rest of it empty.
    #[test]
    fn the_phone_menu_buttons_always_share_one_row() {
        for viewport in [320.0f32, 360.0, 375.0, 393.0, 412.0, 430.0, 480.0, 540.0, 599.0] {
            for (tx, sub) in [(true, false), (true, true), (false, false), (false, true)] {
                let s = a_phone_strip(viewport, tx, sub);
                let what = format!("{viewport} pt, tx={tx} sub={sub}");
                assert!(s.rows <= 3, "{what}: the strip took {} rows", s.rows);
                assert!(
                    s.meter_row <= s.content + 0.5,
                    "{what}: the meter's row wants {} of {}",
                    s.meter_row,
                    s.content
                );
                assert!(
                    (PHONE_SMETER_MIN_W..=PHONE_SMETER_MAX_W).contains(&s.tail.meter_w),
                    "{what}: the meter came out {} pt",
                    s.tail.meter_w
                );
                let Some(g) = s.tail.grid else {
                    continue;
                };
                let (menu, text_w) = p_menu(tx, sub);
                let n = menu.len() as f32;
                let row = n * g.cell_w + (n - 1.0) * P_GAP;
                assert!(row <= s.content + 0.5, "{what}: the buttons want {row} of {}", s.content);
                // And every label lands inside the cell it is centred in: a
                // chip drawn to an exact size does not clip its text, it lets
                // it hang over the edges.
                let ink = text_w * g.text.unwrap_or(P_TEXT) / P_TEXT;
                assert!(
                    ink + 2.0 * MENU_TEXT_PAD <= g.cell_w + 0.5,
                    "{what}: a {ink} pt label in a {} pt cell",
                    g.cell_w
                );
            }
        }
    }

    /// A 412x915 phone in portrait, the screen the strip is worn on most: the
    /// readout on one row, the meter and the PTT on the next, and five buttons
    /// across the third — each of them *wider* than its label asked for,
    /// because the row is divided between them rather than left part empty.
    #[test]
    fn a_phone_in_portrait_spends_the_row_on_its_buttons() {
        let s = a_phone_strip(412.0, true, false);
        assert!(s.band_mode_shown, "the frequency box had room for the band/mode chip");
        assert_eq!(s.rows, 3, "the strip took {} rows", s.rows);
        let g = s.tail.grid.expect("the buttons take a row of their own");
        assert!(g.text.is_none(), "the labels shrank to {:?} with room to spare", g.text);
        let widest = P_MENU.iter().map(|&(_, w, _)| w).fold(0.0f32, f32::max);
        assert!(g.cell_w > widest, "cells came out {} against a {widest} pt chip", g.cell_w);
        // The meter takes all it may of its row and the PTT — the only chip
        // beside it — takes the rest, so that row reaches the edge too.
        assert_eq!(s.tail.meter_w, PHONE_SMETER_MAX_W);
        assert!(s.tail.lead_extra > 0.0, "the PTT was left at its label width");
        assert!(s.meter_row >= s.content - 6.5, "{} of {} used", s.meter_row, s.content);
    }

    /// A phone in landscape — 852x393 — keeps the meter on the readout's row
    /// (three points short of holding the buttons there too), so the strip is
    /// two rows. The buttons still divide the second, but only up to twice the
    /// chip their labels asked for: a row 816 pt wide would otherwise put "RX"
    /// in a 163 pt button.
    #[test]
    fn a_phone_in_landscape_stops_stretching_its_buttons() {
        let s = a_phone_strip(852.0, true, false);
        assert_eq!(s.rows, 2, "the strip took {} rows", s.rows);
        let g = s.tail.grid.expect("the buttons take a row of their own");
        let widest = P_MENU.iter().map(|&(_, w, _)| w).fold(0.0f32, f32::max);
        assert_eq!(g.cell_w, CHIP_STRETCH_FACTOR * widest, "cells came out {}", g.cell_w);
        // The buttons' row still has to be one the layout will break onto:
        // wider than whatever the meter and the PTT left of the row above.
        let (menu, _) = p_menu(true, false);
        let n = menu.len() as f32;
        let grid_w = n * g.cell_w + (n - 1.0) * P_GAP;
        assert!(
            grid_w > s.content - s.meter_row,
            "a {grid_w} pt row of buttons fits the {} pt left of the row above it",
            s.content - s.meter_row
        );
    }

    /// The plan leans on two things the wrapping layout does, so they are
    /// checked against egui rather than assumed: a block as wide as the row is
    /// given a fresh row of its own rather than squeezed onto the end of the
    /// one it is on, and the cells inside it then divide that row without it
    /// breaking again under them. The strip's skeleton at phone metrics, with
    /// a spacer standing in for the frequency box and the real chips.
    #[test]
    fn the_button_row_is_broken_out_of_the_strip_whole() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        crate::layout::set_tier(&ctx, crate::layout::Tier::Phone);
        crate::theme::apply_metrics(&ctx, crate::layout::Tier::Phone);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(412.0, 915.0),
            )),
            ..Default::default()
        };
        const LABELS: [&str; 5] = ["RX", "VFO", "TX", "DISP", "SYS"];
        let (mut tops, mut right, mut edge) = (Vec::new(), 0.0f32, 0.0f32);
        ctx.run_ui(input, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            ui.with_layout(
                egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true),
                |ui| {
                    let row = ui.max_rect().width();
                    edge = ui.max_rect().right();
                    let gap = ui.spacing().item_spacing.x;
                    let sense = egui::Sense::hover();
                    // The frequency box, which takes the row on a phone held
                    // upright — the case the buttons used to spill in.
                    ui.allocate_exact_size(egui::vec2(row, PHONE_FREQ_H), sense);

                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let mut menu = Vec::new();
                    let mut text_w = 0.0f32;
                    for l in LABELS {
                        menu.push(crate::chrome::chip_width(ui, l, None));
                        text_w = text_w.max(crate::chrome::text_width(ui, l, font.clone()));
                    }
                    let ptt_w = crate::chrome::chip_width(ui, PTT_LABEL, Some(PTT_TEXT));
                    let left = row - (ui.cursor().min.x - ui.max_rect().min.x).max(0.0);
                    let chips = PhoneChips {
                        lead: (1, ptt_w + gap),
                        menu: &menu,
                        text_w,
                        text_size: font.size,
                    };
                    let tail = plan_phone_tail(row, left, &chips, gap);

                    ui.allocate_exact_size(egui::vec2(tail.meter_w, PHONE_SMETER_H), sense);
                    let ptt_h = crate::chrome::chip_height(ui, Some(PTT_TEXT));
                    ui.allocate_exact_size(egui::vec2(ptt_w + tail.lead_extra, ptt_h), sense);

                    let g = tail.grid.expect("the buttons take a row of their own");
                    let h = crate::chrome::chip_height(ui, None);
                    let n = LABELS.len() as f32;
                    let w = n * g.cell_w + (n - 1.0) * gap;
                    ui.allocate_ui_with_layout(
                        egui::vec2(w, h),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            for l in LABELS {
                                let cell = egui::vec2(g.cell_w, h);
                                let r = crate::chrome::chip_sized(ui, false, l, cell).rect;
                                tops.push(r.top());
                                right = right.max(r.right());
                            }
                        },
                    );
                },
            );
        })
        .drop_without_applying_deltas();
        let top = tops[0];
        assert!(tops.iter().all(|t| (t - top).abs() < 0.5), "the buttons landed at {tops:?}");
        assert!(right <= edge + 0.5, "the last button reaches {right} past a {edge} pt edge");
    }

    /// Where the row cannot afford a cell wide enough for "DISP" at the
    /// style's size, every label shrinks by the same factor rather than hang
    /// over the edges of the chip it is centred in. The narrowest phone keeps
    /// its size with five buttons up and gives a fraction of a point with the
    /// sub's sixth; a row narrower than any phone — a desktop window dragged
    /// down to a sliver, which the tier dresses as a phone — gives real
    /// ground, and never past the floor.
    #[test]
    fn a_row_too_narrow_for_the_labels_shrinks_them_into_their_cells() {
        assert!(
            a_phone_strip(320.0, true, false).tail.grid.is_some_and(|g| g.text.is_none()),
            "five buttons on the narrowest phone had to shrink their labels"
        );
        let six = a_phone_strip(320.0, true, true).tail.grid.expect("a row of their own");
        assert!(six.text.is_some_and(|s| (14.0..P_TEXT).contains(&s)), "six came out {six:?}");
        let (menu, text_w) = p_menu(true, true);
        let chips = PhoneChips {
            lead: (2, TOUCH_BAND_CHIP_W + P_GAP + P_PTT_W + P_GAP),
            menu: &menu,
            text_w,
            text_size: P_TEXT,
        };
        let tail = plan_phone_tail(240.0, 240.0, &chips, P_GAP);
        let g = tail.grid.expect("the buttons take a row of their own");
        let size = g.text.expect("the labels had to give");
        assert!((MENU_TEXT_MIN..P_TEXT).contains(&size), "the labels were set at {size} pt");
        assert!(
            text_w * size / P_TEXT + 2.0 * MENU_TEXT_PAD <= g.cell_w + 0.5,
            "a shrunk label still overhangs a {} pt cell",
            g.cell_w
        );
    }

    /// Metrics measured from the touched layout the short strip is laid out
    /// with: a chip stands 41 pt; "VFO" fills a 56 pt chip and "DISP" a 62 pt
    /// one; the band/mode chip runs to 101 pt at its widest label; the PTT
    /// comes out 76 pt wide; the active-VFO tag 9 pt.
    const T_CHIP_H: f32 = 41.0;
    const T_CELL1: f32 = 56.0;
    const T_CELL2: f32 = 62.0;
    const T_BM_W: f32 = 101.0;
    const T_PTT_W: f32 = 76.0;

    fn a_short_strip(avail: f32, tx: bool, sub: bool) -> ShortStrip {
        let f = shipped();
        let chips = StripChips {
            chip_h: T_CHIP_H,
            tag_w: 9.0,
            bm_w: T_BM_W,
            ptt_w: if tx { T_PTT_W } else { 0.0 },
            row1: if sub { (3, T_CELL1) } else { (2, T_CELL1) },
            row2: if tx { (3, T_CELL2) } else { (2, T_CELL2) },
        };
        plan_short_strip(avail, &f, &chips, 8.0, 8.0)
    }

    /// 600 pt is the narrowest viewport the tablet tier dresses; less the top
    /// panel's and `angled_frame`'s margins the strip gets 564. The box, the
    /// PTT and the grid at its minimum all have to land on the one row the
    /// strip is — a block that wrapped would take the very height the strip
    /// exists to give back.
    #[test]
    fn the_short_strip_fits_the_narrowest_short_window() {
        for (tx, sub) in [(true, false), (true, true), (false, false)] {
            let p = a_short_strip(564.0, tx, sub);
            let ptt = if tx { T_PTT_W + 8.0 } else { 0.0 };
            let total = p.box_w + 8.0 + ptt + p.grid_w;
            assert!(total <= 564.0, "tx={tx} sub={sub}: the strip wants {total} of 564");
            assert!(p.digit >= STRIP_DIGIT_MIN, "tx={tx} sub={sub}: digits fell to {}", p.digit);
            // Stretched cells never squeeze a chip below its own label.
            assert!(
                p.cell1_w + 0.5 >= T_CELL1 && p.cell2_w + 0.5 >= T_CELL2,
                "tx={tx} sub={sub}: cells squeezed to {} / {}",
                p.cell1_w,
                p.cell2_w
            );
        }
    }

    /// The screen the strip was drawn for: 1280x720. The readout reaches its
    /// cap and every point the box and the PTT do not take goes to the
    /// buttons — which is what "the buttons scale to fit the width" means —
    /// on a strip nearly half the height of the stacked rows it replaced.
    #[test]
    fn on_a_720p_screen_the_buttons_take_the_slack() {
        let p = a_short_strip(1280.0 - 36.0, true, false);
        assert_eq!(p.digit, STRIP_DIGIT_MAX, "room to spare caps the digits");
        assert!(p.cell1_w > 2.0 * T_CELL1, "row 1 cells stayed at {}", p.cell1_w);
        assert!(p.cell2_w > 2.0 * T_CELL2, "row 2 cells stayed at {}", p.cell2_w);
        // Everything on the strip shares this height. The old tablet layout
        // stacked a 74 pt frequency box over a 74 pt meter-and-menus row.
        assert!(p.box_h <= 90.0, "the strip stands {} pt", p.box_h);
    }

    /// A fresh context dressed with the Desktop tier's metrics on a roomy
    /// viewport — what the condensed-box layout tests draw in.
    fn desktop_ctx() -> (egui::Context, egui::RawInput) {
        let ctx = egui::Context::default();
        crate::layout::set_tier(&ctx, crate::layout::Tier::Desktop);
        crate::theme::apply_metrics(&ctx, crate::layout::Tier::Desktop);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(2560.0, 1440.0),
            )),
            ..Default::default()
        };
        (ctx, input)
    }

    /// Reserve the condensed System box the way the desktop strip does and
    /// draw its two chip rows into it the way `windows_condensed` does, at
    /// zero stretch. Hands back the width the box left for its contents, and
    /// how far each chip reached into it, both measured from the box's inner
    /// left edge.
    fn system_box_and_chips(has_amp: bool) -> (f32, Vec<(String, f32)>) {
        let (ctx, input) = desktop_ctx();
        let mut out = None;
        ctx.run_ui(input, |ui| {
            let mut chips = Vec::new();
            let width = system_rows_w(ui, has_amp, false);
            let room =
                crate::chrome::module_bare_h(ui, width, crate::chrome::MODULE_TALL_H, |ui| {
                    // Read before the rows are drawn: egui grows a Ui's
                    // max_rect to cover content that overflowed it, so
                    // afterwards it reports what the rows took rather than
                    // what the box offered.
                    let (left, room) = (ui.max_rect().left(), ui.max_rect().width());
                    // Left-aligned rather than centred so a chip's reach is
                    // measured from the box edge, the worst case.
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing =
                            egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                        let (top, bottom) =
                            (system_chip_labels_top(), system_chips_bottom_row(has_amp, false));
                        for row in [&top[..], &bottom[..]] {
                            ui.horizontal(|ui| {
                                for label in row {
                                    let right = chip_stretched(ui, false, label, 0.0).rect.right();
                                    chips.push((label.clone(), right - left));
                                }
                            });
                        }
                    });
                    room
                });
            out = Some((room, chips));
        })
        .drop_without_applying_deltas();
        out.expect("the box was drawn")
    }

    /// Every chip in the System box has to fit inside the width the box reserved
    /// for it.
    ///
    /// A module reserves its width before its contents are drawn, and a row that
    /// does not fit is not clipped to the box — it carries on past it, and
    /// whatever crosses the window edge is simply gone. The box was sized 285 pt
    /// by hand for five chips and kept that literal through three more (BANDS,
    /// SCAN, and the widened SETTINGS), by which point the row needed twice the
    /// box: SCAN, SETTINGS and HELP fell off the right-hand edge on any layout
    /// that left the box near the end of a row. Nothing about the chips said so
    /// — they were drawn every frame, just past the edge of the window.
    #[test]
    fn the_condensed_system_box_fits_its_chips() {
        for has_amp in [false, true] {
            let (room, chips) = system_box_and_chips(has_amp);
            assert_eq!(chips.iter().any(|c| c.0 == "AMP"), has_amp);
            for (label, right) in chips {
                assert!(
                    right <= room + 0.5,
                    "has_amp={has_amp}: {label} reaches {right} pt into a box with room for {room}"
                );
            }
        }
    }

    /// Lay the condensed Display box's two rows out with the real chips at
    /// desktop metrics: each row has to fit the width [`chip_row_w`] prices
    /// for it, with and without the WIDE chip.
    #[test]
    fn the_condensed_display_box_fits_its_chips() {
        for has_wide in [false, true] {
            let (ctx, input) = desktop_ctx();
            ctx.run_ui(input, |ui| {
                let row1: &[&str] =
                    if has_wide { &DISPLAY_VIEW_CHIPS } else { &DISPLAY_VIEW_CHIPS[..3] };
                let room = chip_row_w(ui, row1).max(chip_row_w(ui, &DISPLAY_TOOL_CHIPS));
                for row in [row1, &DISPLAY_TOOL_CHIPS[..]] {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = MODULE_ROW_SPACING;
                        for label in row {
                            chip_stretched(ui, false, label, 0.0);
                        }
                        let took = ui.min_rect().width();
                        assert!(
                            took <= room + 0.5,
                            "has_wide={has_wide}: {row:?} took {took} of {room}"
                        );
                    });
                }
            })
            .drop_without_applying_deltas();
        }
    }

    /// The DIV box's rows have to fit the width it reserved, at both of the
    /// mode chip's labels — the box is planned once and the chip cycles under
    /// it, so pricing the shorter one would push RESTART off the right-hand
    /// edge every time the filter was switched to cancelling.
    #[test]
    fn the_diversity_box_fits_its_rows() {
        let (ctx, input) = desktop_ctx();
        ctx.run_ui(input, |ui| {
            let room = div_rows_w(ui) - 2.0 * crate::chrome::MODULE_MARGIN_X;
            for label in DIV_MODE_LABELS {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = MODULE_ROW_SPACING;
                    ui.label(RichText::new("DIV").size(11.0).strong());
                    crate::chrome::chip(ui, false, label);
                    crate::chrome::chip(ui, false, "HOLD");
                    crate::chrome::chip(ui, false, "RESTART");
                    let took = ui.min_rect().width();
                    assert!(took <= room + 0.5, "the {label} row took {took} of {room}");
                });
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = MODULE_ROW_SPACING;
                ui.spacing_mut().slider_width = STRIP_RAIL_W;
                ui.label("Adapt");
                let mut v = 0.5f32;
                crate::chrome::slider(ui, Slider::new(&mut v, 0.0..=1.0).show_value(false));
                let took = ui.min_rect().width();
                assert!(took <= room + 0.5, "the adaptation row took {took} of {room}");
            });
        })
        .drop_without_applying_deltas();
    }

    /// Which of the two rails the transmit box offers, and why each answer is
    /// the one that does something (issue #186).
    ///
    /// The rail replaces the mic one, so getting this wrong does not merely add
    /// a useless control — it takes away a working one, or leaves a dead one in
    /// place of the control the operator went looking for.
    #[test]
    fn the_transmit_audio_rail_appears_where_it_does_something() {
        use sdroxide_types::DeviceCaps;

        // A CAT rig on its sound card: it modulates what we hand it.
        let cat = DeviceCaps { tx_audio: true, ..DeviceCaps::default() };
        // The same rig, with CW going out through its own keyer instead.
        let cat_rig_keyer = DeviceCaps { tx_audio: true, ..DeviceCaps::default() };
        let cat_mcw = DeviceCaps { tx_audio: true, cw_audio_keyed: true, ..DeviceCaps::default() };
        // An SDR we modulate ourselves: the modulator and Drive own the level.
        let sdr = DeviceCaps::default();

        // The modes the report is about.
        for mode in [Mode::Ft8, Mode::Rtty, Mode::Psk, Mode::Aprs, Mode::Rade] {
            assert!(
                digi_tx_level_applies_to(mode, Some(&cat)),
                "{mode:?} transmits through this level and was not offered it"
            );
            assert!(
                !digi_tx_level_applies_to(mode, Some(&sdr)),
                "{mode:?} was offered a level that does nothing on an SDR"
            );
        }

        // Voice and the receive-only modes never reach it.
        for mode in [Mode::Usb, Mode::Lsb, Mode::Nfm, Mode::Am, Mode::Wefax, Mode::Drm] {
            assert!(
                !digi_tx_level_applies_to(mode, Some(&cat)),
                "{mode:?} was offered a level it never uses"
            );
        }

        // CW only where the sound card is in the path. With the rig's own keyer
        // sending, CW leaves as text over the control port.
        assert!(digi_tx_level_applies_to(Mode::Cw, Some(&cat_mcw)), "MCW was not offered a level");
        assert!(
            !digi_tx_level_applies_to(Mode::Cw, Some(&cat_rig_keyer)),
            "a rig-keyed CW mode was offered an audio level it never touches"
        );

        // And before the capabilities have arrived, nothing is offered.
        assert!(!digi_tx_level_applies_to(Mode::Ft8, None));
    }

    /// The envelope processor is offered on the two surfaces that can draw it
    /// exactly where it reaches the air: voice sideband on a radio whose
    /// sideband we make ourselves. The rail went missing from the desktop
    /// strip entirely (issue #294) because the two surfaces did not share this
    /// rule — or any rule.
    #[test]
    fn the_cessb_rail_appears_where_it_does_something() {
        use sdroxide_types::DeviceCaps;

        // An SDR we modulate ourselves — where the processor lives.
        let sdr = DeviceCaps::default();
        // A radio that modulates the audio we send it: a CAT rig on its sound
        // card, and one whose receive stream is demodulated audio too.
        let cat = DeviceCaps { tx_audio: true, ..DeviceCaps::default() };
        let cat_audio_rx = DeviceCaps { audio_mode: true, ..DeviceCaps::default() };

        for mode in [Mode::Usb, Mode::Lsb] {
            assert!(cessb_applies_to(mode, Some(&sdr)), "{mode:?} on an SDR was not offered CESSB");
            for caps in [&cat, &cat_audio_rx] {
                assert!(
                    !cessb_applies_to(mode, Some(caps)),
                    "{mode:?} was offered a processor the radio's own DSP is downstream of"
                );
            }
        }

        // Not in a mode whose payload is the envelope this flattens, nor in
        // one that does not transmit at all.
        for mode in [Mode::Ft8, Mode::Rtty, Mode::Rade, Mode::Nfm, Mode::Am, Mode::Cw, Mode::Drm] {
            assert!(
                !cessb_applies_to(mode, Some(&sdr)),
                "{mode:?} was offered an envelope processor with nothing to flatten"
            );
        }

        // And before the capabilities have arrived, nothing is offered.
        assert!(!cessb_applies_to(Mode::Usb, None));
    }

    /// Lay the condensed TX box's rows and mic column out with real widgets at
    /// desktop metrics and check each fits the width [`tx_rows_fixed_w`] and
    /// [`TX_MIC_COL_W`] price for it — which is what keeps
    /// [`TX_SLIDER_VALUE_W`] and the mic column honest against what egui
    /// actually draws.
    #[test]
    fn the_condensed_tx_box_fits_its_rows() {
        for keyer in [false, true] {
            let (ctx, input) = desktop_ctx();
            ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                let (fixed1, fixed2) = tx_rows_fixed_w(ui, keyer);
                // Both rows are drawn at the rail the box reserves for them.
                let rail = STRIP_RAIL_W;
                ui.spacing_mut().slider_width = rail;
                // 100% is the widest the readouts get, so the rows are laid
                // out at it.
                let (mut drive, mut tune, mut mic) = (1.0f32, 1.0f32, 1.0f32);
                let pct = |v: f64, _| format!("{:.0}%", v * 100.0);
                let row1 = ui
                    .horizontal(|ui| {
                        let size = tx_key_chip_size(ui);
                        crate::chrome::chip_accent_sized(
                            ui,
                            false,
                            RichText::new(" PTT ").size(15.0).strong().color(crate::theme::ALERT()),
                            crate::theme::ALERT(),
                            Color32::WHITE,
                            size,
                        );
                        if keyer {
                            crate::chrome::chip_accent(
                                ui,
                                false,
                                RichText::new(" ▶ ").size(15.0),
                                crate::theme::CYAN(),
                                crate::theme::INK_ON_CYAN(),
                            );
                        }
                        ui.label("Drive");
                        crate::chrome::slider_readout(
                            ui,
                            value_field_w(ui, "100%"),
                            Slider::new(&mut drive, 0.0..=1.0)
                                .show_value(true)
                                .custom_formatter(pct),
                        );
                        ui.min_rect().width()
                    })
                    .inner;
                let row2 = ui
                    .horizontal(|ui| {
                        let size = tx_key_chip_size(ui);
                        crate::chrome::chip_accent_sized(
                            ui,
                            false,
                            RichText::new(" TUNE ").size(15.0),
                            crate::theme::YELLOW(),
                            crate::theme::INK_ON_CYAN(),
                            size,
                        );
                        crate::chrome::chip_accent(
                            ui,
                            false,
                            RichText::new(tr!("topbar-two-tone")).size(15.0),
                            crate::theme::YELLOW(),
                            crate::theme::INK_ON_CYAN(),
                        );
                        ui.label("Tune");
                        crate::chrome::slider_readout(
                            ui,
                            value_field_w(ui, "100%"),
                            Slider::new(&mut tune, 0.0..=1.0)
                                .show_value(true)
                                .custom_formatter(pct),
                        );
                        ui.min_rect().width()
                    })
                    .inner;
                let mic_w = ui
                    .horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Mic").size(10.5));
                            ui.spacing_mut().slider_width = 45.0;
                            crate::chrome::slider_vertical(
                                ui,
                                Slider::new(&mut mic, 0.0..=1.0).vertical().show_value(false),
                            );
                        });
                        ui.min_rect().width()
                    })
                    .inner;
                // The other rail that can stand in that column (issue #186),
                // measured at the widest caption it can show — its caption is
                // its readout, so this is the figure `TX_LEVEL_COL_W` has to
                // cover.
                let mut db = sdroxide_types::TX_AUDIO_LEVEL_MIN_DB;
                let level_w = ui
                    .vertical(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new(format!("{db:.0} dB")).size(10.5));
                            ui.spacing_mut().slider_width = 45.0;
                            crate::chrome::slider_vertical(
                                ui,
                                Slider::new(&mut db, sdroxide_types::TX_AUDIO_LEVEL_MIN_DB..=0.0)
                                    .vertical()
                                    .show_value(false),
                            );
                        });
                        ui.min_rect().width()
                    })
                    .inner;
                // The envelope rail that joins the mic one in voice sideband
                // (issue #294), measured at its caption — which is its name,
                // the widest thing in the column.
                let mut cessb = 0.0f32;
                let cessb_w = ui
                    .vertical(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("CESSB").size(10.5));
                            ui.spacing_mut().slider_width = 45.0;
                            crate::chrome::slider_vertical(
                                ui,
                                Slider::new(&mut cessb, 0.0..=sdroxide_types::CESSB_MAX_DB)
                                    .vertical()
                                    .show_value(false),
                            );
                        });
                        ui.min_rect().width()
                    })
                    .inner;
                let (room1, room2) = (fixed1 + rail, fixed2 + rail);
                assert!(row1 <= room1 + 0.5, "keyer={keyer}: row 1 took {row1} of {room1}");
                assert!(row2 <= room2 + 0.5, "keyer={keyer}: row 2 took {row2} of {room2}");
                assert!(mic_w <= TX_MIC_COL_W + 0.5, "the mic column took {mic_w}");
                assert!(
                    level_w <= TX_LEVEL_COL_W + 0.5,
                    "the transmit-audio column took {level_w} of {TX_LEVEL_COL_W}"
                );
                assert!(
                    cessb_w <= TX_CESSB_COL_W + 0.5,
                    "the CESSB column took {cessb_w} of {TX_CESSB_COL_W}"
                );
            })
            .drop_without_applying_deltas();
        }
    }

    /// The desktop meter's box has no ceiling — the needle face is what caps
    /// and centres its own scale (see `smeter::NEEDLE_FACE_MAX_W`), so however
    /// wide the packer draws the box, the ends of the scale stay inside a
    /// [`crate::chrome::MODULE_TALL_H`] box.
    #[test]
    fn the_stretched_desktop_smeter_keeps_its_scale_inside_its_box() {
        let h = crate::chrome::MODULE_TALL_H;
        let k = (h / 72.0).clamp(0.55, 2.0);
        let room = h - 13.0 * k;
        let half: f32 = 31.0_f32.to_radians();
        for w in [SMETER_W, 439.0, 1000.0, 4000.0] {
            let chord = w.min(crate::widgets::smeter::NEEDLE_FACE_MAX_W);
            let rad = ((chord - 14.0) / (2.0 * half.sin())).max(24.0);
            let extent = rad * (1.0 - half.cos());
            assert!(extent <= room, "a {w} pt wide box spans an arc of {extent} in {room} pt");
        }
    }

    /// Shorthand for the packer tests: a rigid box, and a flexible one.
    fn rigid(w: f32) -> StripBox {
        StripBox { w, flex: 0.0, max_w: w }
    }
    fn flexible(w: f32, flex: f32, max_w: f32) -> StripBox {
        StripBox { w, flex, max_w }
    }

    #[test]
    fn the_packer_keeps_one_row_and_fills_it() {
        let plan =
            plan_top_strip(1000.0, 8.0, &[rigid(300.0), flexible(200.0, 1.0, 400.0), rigid(300.0)]);
        assert_eq!(plan.rows.len(), 1, "everything fits one row");
        let row = &plan.rows[0];
        assert_eq!(row.boxes, 0..3);
        assert_eq!(row.widths[0], 300.0, "a rigid box never grows");
        assert_eq!(row.widths[2], 300.0);
        // The flexible box absorbed the slack: the row spans avail - 2.
        let total: f32 = row.widths.iter().sum::<f32>() + 2.0 * 8.0;
        assert!((total - 998.0).abs() < 0.6, "the row spans {total} of 998");
    }

    #[test]
    fn the_rig_box_does_not_stretch_into_dead_space() {
        let rig = rig_strip_box(100.0);
        for avail in [600.0, 900.0, 1400.0] {
            let boxes = [rig, flexible(200.0, 2.0, 600.0), flexible(150.0, 1.0, 400.0)];
            let plan = plan_top_strip(avail, 8.0, &boxes);
            assert_eq!(plan.rows.len(), 1);
            assert_eq!(plan.rows[0].widths[0], rig.w);
        }
    }

    #[test]
    fn the_preferred_rx_rig_row_never_costs_an_extra_row() {
        let boxes = [rigid(300.0), rigid(200.0), rigid(300.0), rigid(100.0), rigid(200.0)];
        let plan = plan_top_strip_with_rx_rig(700.0, 0.0, &boxes, Some((2, 3)));
        assert_eq!(plan.rows.len(), 2);
        assert_eq!(plan.rows[1].boxes, 2..5);

        let boxes = [rigid(150.0), rigid(200.0), rigid(150.0), rigid(300.0)];
        let plan = plan_top_strip_with_rx_rig(500.0, 0.0, &boxes, Some((1, 2)));
        assert_eq!(plan.rows.len(), 2);
        assert_eq!(plan.rows[0].boxes, 0..3, "keep RX and RIG together when RX cannot start a row");

        let boxes = [rigid(150.0), rigid(300.0), rigid(300.0), rigid(150.0)];
        let plan = plan_top_strip_with_rx_rig(500.0, 0.0, &boxes, Some((1, 2)));
        assert_eq!(plan.rows.len(), 2);
        assert_eq!(plan.rows[0].boxes, 0..2, "fall back when RX and RIG cannot fit together");
    }

    #[test]
    fn moving_tx_before_rx_is_skipped_when_it_would_cost_a_row() {
        let boxes = [rigid(100.0), rigid(400.0), rigid(200.0), rigid(100.0)];
        assert!(!move_keeps_row_count(500.0, 0.0, &boxes, 3, 1));
        assert!(move_keeps_row_count(700.0, 0.0, &boxes, 3, 1));
    }

    #[test]
    fn the_packer_prefers_balanced_rows_over_first_fit() {
        // First-fit would take three boxes on the first row and leave the
        // fourth almost alone: [300 300 300 | 550], leftovers 50 and 400.
        // Breaking after two spreads it: [300 300 | 300 550], 350 and 100.
        let boxes = [rigid(300.0), rigid(300.0), rigid(300.0), rigid(550.0)];
        let plan = plan_top_strip(950.0, 0.0, &boxes);
        assert_eq!(plan.rows.len(), 2, "two rows still suffice");
        assert_eq!(plan.rows[0].boxes, 0..2);
        assert_eq!(plan.rows[1].boxes, 2..4);
    }

    #[test]
    fn a_three_row_strip_comes_out_even() {
        // Six equal boxes over three rows land two per row — never a lone
        // box on the last row the way first-fit's tail would leave it.
        let plan = plan_top_strip(700.0, 0.0, &[rigid(300.0); 6]);
        assert_eq!(plan.rows.len(), 3);
        for (i, row) in plan.rows.iter().enumerate() {
            assert_eq!(row.boxes.len(), 2, "row {i} carries {:?}", row.boxes);
        }
    }

    #[test]
    fn the_packer_never_reorders() {
        let boxes = [rigid(500.0), rigid(200.0), rigid(400.0), rigid(100.0), rigid(450.0)];
        let plan = plan_top_strip(800.0, 8.0, &boxes);
        let mut next = 0;
        for row in &plan.rows {
            assert_eq!(row.boxes.start, next, "rows are contiguous and in order");
            next = row.boxes.end;
        }
        assert_eq!(next, boxes.len(), "every box was placed exactly once");
    }

    #[test]
    fn stretch_water_fills_against_the_caps() {
        // 98 points of slack for two flexible boxes with equal flex: the
        // capped one takes its 40 and hands the rest to the open one.
        let boxes = [rigid(300.0), flexible(200.0, 1.0, 240.0), flexible(200.0, 1.0, 1000.0)];
        let plan = plan_top_strip(800.0, 0.0, &boxes);
        let row = &plan.rows[0];
        assert_eq!(row.widths[0], 300.0);
        assert!((row.widths[1] - 240.0).abs() < 0.6, "the capped box stops at its cap");
        assert!((row.widths[2] - 258.0).abs() < 0.6, "the open box takes the rest");
        assert_eq!(row.extra_gap, 0.0);
    }

    #[test]
    fn a_row_of_capped_boxes_justifies_the_rest() {
        let boxes = [flexible(200.0, 1.0, 220.0), flexible(200.0, 1.0, 220.0)];
        let plan = plan_top_strip(600.0, 0.0, &boxes);
        let row = &plan.rows[0];
        assert_eq!(row.widths, vec![220.0, 220.0]);
        // 598 - 440 justified into the one gap between the two boxes.
        assert!((row.extra_gap - 158.0).abs() < 0.6, "extra gap came out {}", row.extra_gap);
    }

    #[test]
    fn an_oversize_box_gets_a_row_of_its_own() {
        let boxes = [rigid(300.0), rigid(900.0), rigid(300.0)];
        let plan = plan_top_strip(800.0, 8.0, &boxes);
        assert_eq!(plan.rows.len(), 3, "the oversize box forces its neighbours off");
        assert_eq!(plan.rows[1].boxes, 1..2);
        assert_eq!(plan.rows[1].widths[0], 900.0, "an oversize box keeps its width");
    }

    /// Leftover is only worth having on a row whose boxes can spend it.
    /// Natural balance would break these four evenly and leave 400 pt dead on
    /// each row; putting the bottomless box alone up top leaves 100 pt dead in
    /// total, and the packer has to prefer that.
    #[test]
    fn leftover_goes_where_it_can_be_absorbed() {
        let boxes = [flexible(300.0, 1.0, f32::INFINITY), rigid(300.0), rigid(300.0), rigid(300.0)];
        let plan = plan_top_strip(1000.0, 0.0, &boxes);
        assert_eq!(plan.rows.len(), 2);
        assert_eq!(plan.rows[0].boxes, 0..1, "the absorber takes the emptier row");
        assert_eq!(plan.rows[1].boxes, 1..4);
        assert!((plan.rows[0].widths[0] - 998.0).abs() < 0.6, "and swallows all of it");
    }

    /// The strip trades digit size for a whole row: design-width 450 forces a
    /// second row here, and 400 is the widest frequency box that packs into
    /// one — the search has to land just under it, and never lower.
    #[test]
    fn digits_shrink_just_enough_to_save_a_row() {
        let rest = [rigid(300.0), rigid(300.0)];
        let w = freq_w_for_fewest_rows(1000.0, 0.0, 450.0, 350.0, &rest);
        assert!((w - 400.0).abs() < 1.0, "the freq box came back {w}");
        let boxes = [rigid(w), rest[0], rest[1]];
        assert_eq!(rows_needed(1000.0, 0.0, &boxes), 1, "and one row now holds it");
    }

    /// When even the narrowest readout saves nothing — three rows either way
    /// here — the digits stay at their design size.
    #[test]
    fn digits_hold_their_design_size_when_no_row_is_saved() {
        let rest = [rigid(660.0), rigid(660.0)];
        let w = freq_w_for_fewest_rows(1000.0, 0.0, 450.0, 350.0, &rest);
        assert_eq!(w, 450.0);
    }

    /// Every box on the desktop strip, priced the way [`SdroxideApp::desktop_strip`]
    /// prices it, for a transmit-capable CAT rig with a full-band lane and no
    /// front-end gain or decimation of its own — an IC-705 over the LAN, which
    /// is the shape the strip first ran out of room on. Widths only; the boxes
    /// that need an app to measure (the frequency readout's side columns) are
    /// priced at their design figures, which is what a desktop gets.
    fn cat_rig_strip_boxes(ui: &egui::Ui, mode: Mode) -> Vec<StripBox> {
        let fit = ReadoutFit::measure(ui, freq_display::DIGITS);
        let freq_w = 8.0
            + AB_W
            + 10.0
            + fit.width(crate::layout::Tier::Desktop.digit_cap())
            + 12.0
            + RIGHT_W
            + 8.0;
        let vfo = chip_row_w(ui, &vfo_chip_labels(true, false)).max(vfo_offsets_w(ui, true))
            + 2.0 * crate::chrome::MODULE_MARGIN_X
            + 4.0;
        let rx = rx_rows(ui, &[], &[], false, false, mode, false, true).w()
            + 2.0 * crate::chrome::MODULE_MARGIN_X
            + 4.0;
        // A CAT rig modulates our audio, so a digital mode there draws the
        // transmit-audio rail rather than the mic one — and it is the wider of
        // the two. It is also why no CESSB rail joins them: the envelope is
        // built in the rig's own DSP, so the column is priced through the
        // strip's own rule rather than assumed away (issue #294).
        let caps = sdroxide_types::DeviceCaps { tx_audio: true, ..Default::default() };
        let side = if mode.takes_digi_tx_audio() { TX_LEVEL_COL_W } else { TX_MIC_COL_W }
            + if cessb_applies_to(mode, Some(&caps)) {
                MODULE_ROW_SPACING + TX_CESSB_COL_W
            } else {
                0.0
            };
        let tx = tx_rows_w_for(ui, mode.allows_voice_keyer(), side);
        let display = chip_row_w(ui, &DISPLAY_VIEW_CHIPS).max(chip_row_w(ui, &DISPLAY_TOOL_CHIPS))
            + 2.0 * crate::chrome::MODULE_MARGIN_X;
        let system = system_rows_w(ui, false, false);
        vec![
            StripBox { w: freq_w, flex: 0.0, max_w: freq_w },
            StripBox { w: SMETER_W, flex: 3.0, max_w: f32::INFINITY },
            StripBox { w: vfo, flex: 1.0, max_w: vfo + VFO_STRETCH_MAX },
            StripBox { w: rx, flex: 2.0, max_w: rx + RAIL_STRETCH_MAX },
            StripBox { w: tx, flex: 2.0, max_w: tx + RAIL_STRETCH_MAX },
            StripBox { w: display, flex: 1.0, max_w: display * CHIP_STRETCH_FACTOR },
            StripBox { w: system, flex: 1.0, max_w: system * CHIP_STRETCH_FACTOR },
        ]
    }

    /// A typed width has to leave the signal where it was.
    ///
    /// Issue #371 asked for 2700 exactly; a field that reached it by walking
    /// the passband off the station would be no better than the drag it
    /// replaces.
    #[test]
    fn a_typed_width_grows_the_passband_the_way_the_mode_wants() {
        // A sideband keeps its low cut — the one nearest the carrier — and
        // moves the far edge, which is what a rig's own BW control does.
        assert_eq!(width_to_edges(Mode::Usb, 150.0, 2850.0, 2200.0), (150.0, 2350.0));
        // ... on whichever side of the carrier the mode lives.
        assert_eq!(width_to_edges(Mode::Lsb, -2850.0, -150.0, 2200.0), (-2350.0, -150.0));
        // CW is centred on the note being copied, so it grows both ways: a
        // wider filter must not walk the tone towards an edge.
        assert_eq!(width_to_edges(Mode::Cw, 450.0, 950.0, 1000.0), (200.0, 1200.0));
        // A channel about the carrier is symmetric by construction.
        assert_eq!(width_to_edges(Mode::Am, -5000.0, 5000.0, 6000.0), (-3000.0, 3000.0));
        // ISB's number is the width of one sideband, because the two carry
        // different audio into different ears.
        assert_eq!(width_to_edges(Mode::Isb, -2850.0, 2850.0, 2000.0), (-2000.0, 2000.0));
        assert_eq!(filter_width_hz(Mode::Isb, -2850.0, 2850.0), 2850.0);
        assert_eq!(filter_width_hz(Mode::Usb, 150.0, 2850.0), 2700.0);
    }

    /// A CW preset is a width, not a place: the table is written about the
    /// 700 Hz default sidetone, and an operator copying at 500 would otherwise
    /// be handed a passband with their own note on the edge of it.
    #[test]
    fn cw_presets_follow_the_operators_own_pitch() {
        assert_eq!(preset_edges(Mode::Cw, 575.0, 825.0, 500.0), (375.0, 625.0));
        assert_eq!(preset_edges(Mode::Cw, 575.0, 825.0, 700.0), (575.0, 825.0));
        // Every other mode's presets say where the passband goes as well as how
        // wide it is, and are taken as written.
        assert_eq!(preset_edges(Mode::Usb, 150.0, 2850.0, 500.0), (150.0, 2850.0));
    }

    /// The chip's label must never outgrow what [`RxChip::width_label`]
    /// reserves for it, or the box breathes as the filter is dragged.
    #[test]
    fn the_bw_chip_never_outgrows_its_reservation() {
        let (ctx, input) = desktop_ctx();
        let mut over = Vec::new();
        // Measuring this many distinct labels grows the font atlas, and a
        // `FullOutput` dropped with an unapplied texture delta panics — so the
        // run hands its verdict back rather than asserting inside it.
        let mut out = ctx.run_ui(input, |ui| {
            let reserved = RxChip::Bw.width(ui);
            for mode in Mode::ALL {
                let max = mode.max_filter_hz();
                for (lo, hi) in [
                    mode.default_filter(),
                    (-max, max),
                    (0.0, crate::input::MIN_FILTER_HZ),
                    (150.0, 2850.0),
                ] {
                    let label = bw_chip_label(mode, lo, hi);
                    let w = crate::chrome::chip_width(ui, &label, None);
                    if w > reserved + 0.5 {
                        over.push(format!(
                            "{mode:?} {lo}..{hi} reads {label:?} at {w} pt, over the \
                             {reserved} pt reserved"
                        ));
                    }
                }
            }
        });
        out.textures_delta.clear();
        assert!(over.is_empty(), "{}", over.join("\n"));
    }

    /// The narrowest window the desktop tier takes still packs the whole strip
    /// into two rows — in every mode, including the ones that hang another
    /// chip or two on the RX box.
    ///
    /// It did not, and that is what [`STRIP_RAIL_W`] is for: with the Vol, SQL,
    /// Drive and Tune rails each reserved at the style's 84 pt, RX + TX +
    /// Display + System came to more than one row could hold, so System — and
    /// on a slightly narrower pane Display with it — spilled onto a third row
    /// while the S-meter above sat stretched over 300 pt of slack it had no use
    /// for. A third row costs the waterfall a whole module height; two shorter
    /// rails cost it nothing.
    ///
    /// The modes are here for the second half of issue #152. A CAT rig has no
    /// front-end gain and no decimation, so its receive row is a volume rail
    /// and — outside SSB, which is the only one of these four with an AGC —
    /// nothing else, while the chip run underneath grows a DRM light or an
    /// RDS one. Left whole under the squelch rail that run took the RX box to
    /// 498 pt and the strip to three rows; [`rx_rows`] breaks it across the
    /// two rows instead and the box comes back inside 330.
    #[test]
    fn the_desktop_strip_packs_a_cat_rig_into_two_rows() {
        let (ctx, input) = desktop_ctx();
        ctx.run_ui(input, |ui| {
            // `top_bar` sets the strip's own inter-box gap before it packs.
            let gap = 8.0;
            // 1400 pt is where `layout::tier_for` starts calling a window a
            // desktop; the top panel's 8+8 margin and `angled_frame`'s 10+10
            // come off it before the packer sees it.
            // FFT · SPEC · FIT / CTR · SKIM · ISM, SOLAR among the window
            // chips, makes the Display box a few points wider: a CAT rig's
            // second row needs about 1368 pt, so it is checked at 1410.
            let avail = 1410.0 - 16.0 - 20.0;
            for mode in [Mode::Lsb, Mode::Nfm, Mode::Wfm, Mode::Drm] {
                let boxes = cat_rig_strip_boxes(ui, mode);
                let widths: Vec<f32> = boxes.iter().map(|b| b.w).collect();
                assert_eq!(
                    rows_needed(avail, gap, &boxes),
                    2,
                    "in {mode:?} the strip wants {rows} rows of a {avail} pt pane; \
                     boxes {widths:?}",
                    rows = rows_needed(avail, gap, &boxes),
                );
            }
        })
        .drop_without_applying_deltas();
    }

    /// The rail issue #294 put back costs the desktop strip no row: on the
    /// widest shape that draws it — an SDR in sideband with a front-end gain,
    /// a decimation chip and its AGC switched off, so every receive control is
    /// on the strip at once — the strip breaks into the same rows with the
    /// column as without it, at every width the desktop tier covers.
    ///
    /// A column is cheap and a row is not: a third row costs the waterfall a
    /// whole module height, which is what [`STRIP_RAIL_W`] exists to avoid.
    #[test]
    fn the_cessb_rail_costs_the_desktop_strip_no_row() {
        let (ctx, input) = desktop_ctx();
        ctx.run_ui(input, |ui| {
            let mut boxes = cat_rig_strip_boxes(ui, Mode::Lsb);
            // The receive box an SDR draws, in place of the CAT rig's.
            let rx = rx_rows(ui, &["Gain".to_string()], &[], true, true, Mode::Lsb, false, false)
                .w()
                + 2.0 * crate::chrome::MODULE_MARGIN_X
                + 4.0;
            boxes[3] = StripBox { w: rx, flex: 2.0, max_w: rx + RAIL_STRETCH_MAX };
            let tx_w = |cessb: bool| {
                tx_rows_w_for(
                    ui,
                    true,
                    TX_MIC_COL_W + if cessb { MODULE_ROW_SPACING + TX_CESSB_COL_W } else { 0.0 },
                )
            };
            for avail in [1364.0, 1600.0, 1884.0, 2524.0, 3400.0] {
                let rows = |cessb: bool| {
                    let mut boxes = boxes.clone();
                    let w = tx_w(cessb);
                    boxes[4] = StripBox { w, flex: 2.0, max_w: w + RAIL_STRETCH_MAX };
                    rows_needed(avail, 8.0, &boxes)
                };
                assert_eq!(
                    rows(true),
                    rows(false),
                    "the CESSB column cost a {avail} pt strip a row: {} against {}",
                    rows(true),
                    rows(false),
                );
            }
        })
        .drop_without_applying_deltas();
    }

    /// Up to three gain stages and a front-end chip against the one-stage box
    /// (measured 2026-11-09 for HDZ: "bringen wir drei unter?"): no row lost
    /// from 1800 pt on, and two stages lose none at any width with the AGC on.
    #[test]
    fn three_gain_stages_cost_the_desktop_strip_no_row() {
        let (ctx, input) = desktop_ctx();
        ctx.run_ui(input, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
            let mut boxes = cat_rig_strip_boxes(ui, Mode::Lsb);
            let display = chip_row_w(ui, &DISPLAY_VIEW_CHIPS)
                .max(chip_row_w(ui, &DISPLAY_TOOL_CHIPS))
                + 2.0 * crate::chrome::MODULE_MARGIN_X;
            boxes[5] = StripBox { w: display, flex: 1.0, max_w: display * CHIP_STRETCH_FACTOR };
            let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            let one = names(&["Gain"]);
            let rx888 = names(&["ATT", "VGA"]);
            let rtl = names(&["LNA", "MIX", "IF"]);
            let range: &[&[&str]] = &[FrontChip::RX888_VGA_RANGE.labels];
            for agc_off in [false, true] {
                let rx_w = |rails: &[String], front: &[&[&str]]| {
                    rx_rows(ui, rails, front, true, agc_off, Mode::Lsb, false, false).w()
                        + 2.0 * crate::chrome::MODULE_MARGIN_X
                        + 4.0
                };
                for avail in [1280.0, 1364.0, 1440.0, 1600.0, 1700.0, 1800.0, 1920.0, 2560.0] {
                    let rows = |w: f32| {
                        let mut boxes = boxes.clone();
                        boxes[3] = StripBox { w, flex: 2.0, max_w: w + RAIL_STRETCH_MAX };
                        rows_needed(avail, 8.0, &boxes)
                    };
                    let base = rows(rx_w(&one, &[]));
                    for (what, w) in [("RX-888", rx_w(&rx888, range)), ("RTL", rx_w(&rtl, &[]))] {
                        // Measured: two stages and the chip never cost a row with
                        // the AGC on; three, or the manual rail beside two, can
                        // between 1600 and 1700 pt — and nothing does from
                        // 1800 pt, the width HDZ runs the window at.
                        let holds = avail >= 1800.0 || (what == "RX-888" && !agc_off);
                        if holds {
                            assert_eq!(rows(w), base, "{what} cost a {avail} pt strip a row");
                        }
                    }
                }
            }
        })
        .drop_without_applying_deltas();
    }

    /// And the box the packer's slack lands on stays a control box rather than
    /// becoming a 500 pt banner: whatever the row has spare, the VFO/RIT box
    /// takes at most [`VFO_STRETCH_MAX`] of it.
    #[test]
    fn the_vfo_box_does_not_swallow_a_rows_slack() {
        let (ctx, input) = desktop_ctx();
        ctx.run_ui(input, |ui| {
            let boxes = cat_rig_strip_boxes(ui, Mode::Lsb);
            let plan = plan_top_strip(1364.0, 8.0, &boxes);
            let vfo = plan
                .rows
                .iter()
                .find_map(|r| r.boxes.clone().position(|i| i == 2).map(|j| r.widths[j]))
                .expect("the VFO box was placed");
            assert!(
                vfo <= boxes[2].w + VFO_STRETCH_MAX + 0.5,
                "the VFO box came out {vfo} pt against a natural {}",
                boxes[2].w,
            );
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn the_clipboard_chip_fills_pastes_and_empties() {
        use super::{ClipClick, clip_click, clip_mhz};
        // Empty: left fills, right does nothing.
        assert_eq!(clip_click(false, true, false), Some(ClipClick::Copy));
        assert_eq!(clip_click(false, false, true), None);
        // Filled: left pastes, right empties.
        assert_eq!(clip_click(true, true, false), Some(ClipClick::Paste));
        assert_eq!(clip_click(true, false, true), Some(ClipClick::Clear));
        // No click, nothing.
        assert_eq!(clip_click(true, false, false), None);
        // The tooltip's dial.
        assert_eq!(clip_mhz(14_230_000.0), "14.230 MHz");
        assert_eq!(clip_mhz(145_537_500.0), "145.5375 MHz");
        assert_eq!(clip_mhz(7_074_010.0), "7.07401 MHz");
        assert_eq!(clip_mhz(10_000_000.0), "10.000 MHz");
    }

    /// Lay the condensed VFO/RIT box's rows out with real chips and drag
    /// values at desktop metrics and check both fit the width
    /// [`vfo_offsets_w`] and [`chip_row_w`] price — which is what keeps
    /// [`HZ_FIELD_W`] honest, in both the RX-only and the transmit-capable
    /// shape.
    #[test]
    fn the_condensed_vfo_box_fits_its_rows() {
        for (tx_capable, clip) in [(false, false), (true, false), (false, true), (true, true)] {
            let (ctx, input) = desktop_ctx();
            ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                let chips = vfo_chip_labels(tx_capable, clip);
                let room = chip_row_w(ui, &chips).max(vfo_offsets_w(ui, tx_capable)) + 4.0;
                let row1 = ui
                    .horizontal(|ui| {
                        for label in chips {
                            chip_stretched(ui, false, label, 0.0);
                        }
                        ui.min_rect().width()
                    })
                    .inner;
                let row2 = ui
                    .horizontal(|ui| {
                        let mut hz = -9999i32;
                        crate::chrome::chip(ui, false, "RIT");
                        ui.add_sized(
                            [HZ_FIELD_W, 22.0],
                            DragValue::new(&mut hz).speed(5).range(-9999..=9999).suffix(" Hz"),
                        );
                        if tx_capable {
                            crate::chrome::chip(ui, false, "XIT");
                            ui.add_sized(
                                [HZ_FIELD_W, 22.0],
                                DragValue::new(&mut hz).speed(5).range(-9999..=9999).suffix(" Hz"),
                            );
                        }
                        ui.min_rect().width()
                    })
                    .inner;
                assert!(
                    row1 <= room + 0.5,
                    "tx={tx_capable} clip={clip}: row 1 took {row1} of {room}"
                );
                assert!(row2 <= room + 0.5, "tx={tx_capable}: row 2 took {row2} of {room}");
            })
            .drop_without_applying_deltas();
        }
    }

    /// On the air through a repeater the readout follows the transmitter onto
    /// the repeater's input, and says so in the alert red. Off the air, and on
    /// simplex, it is the dial in the resting amber — which is every other
    /// moment of every other mode.
    #[test]
    fn the_readout_follows_the_transmitter_onto_a_repeaters_input() {
        let mut state = RadioState::default();
        state.vfo_a_hz = 145_712_500.0;
        state.vfo_b_hz = 145_712_500.0;

        // Simplex: the dial, whether or not anything is keyed.
        for tx in [false, true] {
            assert_eq!(
                readout_for(&state, tx, false, 700.0),
                (145_712_500.0, None, 0.0),
                "simplex, tx={tx}"
            );
        }

        state.repeater.shift = Shift::Minus;
        state.repeater.offset_hz = 600_000;
        // Shifted but listening: still the output, because that is what is
        // being listened to.
        assert_eq!(readout_for(&state, false, false, 700.0), (145_712_500.0, None, 0.0));
        // Keyed: the input, in the alert red, and the offset comes back so a
        // turn of the dial on those digits still moves the VFO by what was
        // turned rather than jumping it by the shift.
        let (shown, ink, offset) = readout_for(&state, true, false, 700.0);
        assert_eq!(shown, 145_112_500.0);
        assert_eq!(offset, -600_000.0);
        assert_eq!(ink, Some(crate::theme::ALERT()));
        assert_eq!(shown - offset, state.active_freq_hz(), "an edit maps back to the dial");

        // A shift stacked on XIT reads as the frequency that actually goes
        // out, not as the repeater's share of it.
        state.xit = sdroxide_types::OffsetState { enabled: true, hz: 250 };
        assert_eq!(readout_for(&state, true, false, 700.0).0, 145_112_750.0);
    }

    /// A CW dial sits a sidetone pitch below the signal, so an operator reading
    /// the dial is doing arithmetic to get the number they would put in the log
    /// or quote on the air. Asked for it, the readout does the arithmetic —
    /// and hands back the offset, so tuning those digits still moves the dial
    /// by what was turned rather than jumping it by the pitch.
    #[test]
    fn cw_can_read_the_signal_rather_than_the_dial() {
        let mut state = RadioState::default();
        state.vfo_a_hz = 14_050_000.0;
        state.vfo_b_hz = 14_050_000.0;
        state.rx[0].mode = Mode::Cw;

        // Off: the dial, as every other radio shows it.
        assert_eq!(readout_for(&state, false, false, 700.0), (14_050_000.0, None, 0.0));

        // On: the signal, which is the pitch above it.
        let (shown, ink, offset) = readout_for(&state, true, true, 700.0);
        assert_eq!(shown, 14_050_700.0);
        assert_eq!(offset, 700.0);
        assert_eq!(ink, None, "reading the signal is not an alert condition");
        assert_eq!(shown - offset, state.active_freq_hz(), "an edit maps back to the dial");

        // It follows the pitch the operator is actually copying at, not a
        // fixed 700 — the CW panel moves that with its ± buttons and with a
        // click on the waterfall.
        assert_eq!(readout_for(&state, false, true, 450.0).0, 14_050_450.0);

        // And it agrees with what the CW panel and the log already show.
        assert_eq!(shown, Mode::Cw.on_air_hz(state.active_freq_hz(), 700.0));

        // Only CW: the setting says nothing about any other mode.
        state.rx[0].mode = Mode::Usb;
        assert_eq!(readout_for(&state, false, true, 700.0), (14_050_000.0, None, 0.0));
    }

    /// The transmitter wins. A repeater shift has RF going somewhere else and
    /// that matters more than which end of the sidetone is being read.
    #[test]
    fn a_repeater_shift_outranks_the_cw_readout() {
        let mut state = RadioState::default();
        state.vfo_a_hz = 145_712_500.0;
        state.vfo_b_hz = 145_712_500.0;
        state.rx[0].mode = Mode::Cw;
        state.repeater.shift = Shift::Minus;
        state.repeater.offset_hz = 600_000;

        let (shown, ink, _) = readout_for(&state, true, true, 700.0);
        assert_eq!(shown, 145_112_500.0, "the transmit frequency, not the dial plus a pitch");
        assert_eq!(ink, Some(crate::theme::ALERT()));
    }

    /// Draw the band/mode menu for `state` and click the chip labelled
    /// `label`, returning what the menu asked for. Two passes, as `press` does
    /// in the public-SDR browser: the first finds where the label was painted,
    /// the second aims at it.
    fn click_in_band_mode_menu(state: &RadioState, label: &str) -> Vec<Command> {
        click_in_band_mode_menu_ctx(state, label).0
    }

    /// [`click_in_band_mode_menu`], with the context it ran in, for what the
    /// menu leaves in egui's memory rather than asks of the engine.
    fn click_in_band_mode_menu_ctx(
        state: &RadioState,
        label: &str,
    ) -> (Vec<Command>, egui::Context) {
        let (ctx, input) = desktop_ctx();
        // A mode chip is only drawn while its tab is open: open the one the
        // label is on, as the operator would before clicking it.
        if let Some(m) = Mode::ALL.into_iter().find(|m| m.label() == label) {
            let id = mode_tab_id(&ctx);
            ctx.data_mut(|d| d.insert_temp(id, (ModeTab::of(m), state.rx[0].mode)));
        }
        let draw = |input: egui::RawInput, cmds: &mut Vec<Command>| {
            ctx.run_ui(input, |ui| {
                band_mode_menu(
                    ui,
                    state.rx[0].mode,
                    state,
                    None,
                    false,
                    None,
                    true,
                    true,
                    &mut ProbeRow::default(),
                    cmds,
                );
            })
        };
        let first = draw(input.clone(), &mut Vec::new());
        let at = first
            .shapes
            .iter()
            .find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.pos + t.galley.rect.center().to_vec2())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label} is not in the menu"));
        first.drop_without_applying_deltas();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let mut cmds = Vec::new();
        for events in [vec![egui::Event::PointerMoved(at), button(true)], vec![button(false)]] {
            draw(egui::RawInput { events, ..input.clone() }, &mut cmds)
                .drop_without_applying_deltas();
        }
        (cmds, ctx)
    }

    /// The lit digital mode clicked again leaves it: no mode is asked for, and
    /// the curtain is told to fall (the frame then switches back to the voice
    /// mode once it is down). Any other digital chip still picks its mode.
    #[test]
    fn the_lit_digital_mode_clicked_again_lets_the_curtain_fall() {
        let mut state = RadioState::default();
        state.rx[0].mode = Mode::Ft8;
        let (picked, ctx) = click_in_band_mode_menu_ctx(&state, "FT8");
        assert!(picked.is_empty(), "the lit mode was picked again: {picked:?}");
        let drop = ctx.data(|d| d.get_temp::<bool>(crate::app::frame::curtain_drop_id()));
        assert_eq!(drop, Some(true), "the curtain was not told to fall");

        let (picked, ctx) = click_in_band_mode_menu_ctx(&state, "JS8");
        assert!(picked.contains(&Command::SetMode { rx: RxId::Main, mode: Mode::Js8 }));
        let drop = ctx.data(|d| d.get_temp::<bool>(crate::app::frame::curtain_drop_id()));
        assert_eq!(drop, None, "another digital mode let the curtain fall");
    }

    /// HD Radio stays on the mode row on a station without an nrsc5, but
    /// greyed out: a click on it asks for nothing (issue #488). With the
    /// library there, the same click picks the mode — so the test is of the
    /// greying, not of a chip that could never be clicked.
    #[test]
    fn a_mode_the_station_cannot_run_is_offered_but_cannot_be_picked() {
        let mut state = RadioState::default();
        let picked = click_in_band_mode_menu(&state, "HD RADIO");
        assert!(
            picked.contains(&Command::SetMode { rx: RxId::Main, mode: Mode::HdRadio }),
            "{picked:?}"
        );

        state.hd_radio_unavailable = Some("no libnrsc5 here".into());
        assert_eq!(state.mode_unavailable(Mode::HdRadio), Some("no libnrsc5 here"));
        assert_eq!(state.mode_unavailable(Mode::Wfm), None);
        let picked = click_in_band_mode_menu(&state, "HD RADIO");
        assert!(picked.is_empty(), "a greyed-out chip asked for {picked:?}");

        state.hd_radio_unavailable =
            Some("Icom LAN provides only AF or a 12 kHz IF; HD Radio requires wideband I/Q".into());
        assert!(click_in_band_mode_menu(&state, "HD RADIO").is_empty());
        assert!(
            click_in_band_mode_menu(&state, "WFM")
                .contains(&Command::SetMode { rx: RxId::Main, mode: Mode::Wfm })
        );
    }

    /// Open the band/mode menu on a `screen`-sized viewport and measure the
    /// popup it produced.
    fn band_menu_rect(screen: egui::Vec2) -> egui::Rect {
        let ctx = egui::Context::default();
        let tier = crate::layout::tier_for(screen, sdroxide_types::LayoutMode::Auto);
        crate::layout::set_tier(&ctx, tier);
        crate::theme::apply_metrics(&ctx, tier);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
            ..Default::default()
        };
        let state = RadioState::default();
        let menu = |ui: &mut egui::Ui| {
            let btn = crate::chrome::chip(ui, false, "20m · USB");
            let id = egui::Popup::default_response_id(&btn);
            crate::chrome::menu_popup(ui, &btn, |ui| {
                band_mode_menu(
                    ui,
                    state.rx[0].mode,
                    &state,
                    None,
                    false,
                    None,
                    true,
                    true,
                    &mut ProbeRow::default(),
                    &mut Vec::new(),
                );
            });
            id
        };
        // The first pass gives the chip an id; then it is opened and laid out.
        let mut id = None;
        ctx.run_ui(input(), |ui| id = Some(menu(ui))).drop_without_applying_deltas();
        let id = id.expect("the chip was drawn");
        egui::Popup::open_id(&ctx, id);
        ctx.run_ui(input(), |ui| {
            menu(ui);
        })
        .drop_without_applying_deltas();
        ctx.memory(|m| m.area_rect(id)).expect("the menu was shown")
    }

    #[test]
    fn the_step_snaps_only_when_asked_and_only_once() {
        // Off: exactly the step, from anywhere.
        assert_eq!(stepped_hz(27_265_436.0, 1000.0, false), 27_266_436.0);
        assert_eq!(stepped_hz(27_265_600.0, -2000.0, false), 27_263_600.0);
        // On: the first press lands on the grid, in the direction pressed —
        // never against it, however close the other grid point is...
        assert_eq!(stepped_hz(27_265_436.0, 1000.0, true), 27_266_000.0);
        assert_eq!(stepped_hz(27_265_600.0, -1000.0, true), 27_265_000.0);
        assert_eq!(stepped_hz(7_074_300.0, 1000.0, true), 7_075_000.0);
        // ...and once the dial is on it, the step applies.
        assert_eq!(stepped_hz(27_265_000.0, 1000.0, true), 27_266_000.0);
        assert_eq!(stepped_hz(27_265_000.0, -1000.0, true), 27_264_000.0);
        // Never below zero, snapping or stepping.
        assert_eq!(stepped_hz(400.0, -1000.0, false), 0.0);
        assert_eq!(stepped_hz(400.0, -1000.0, true), 0.0);
    }

    /// Every step on the row walks the dial steadily in the direction pressed,
    /// with snapping on: a press never undoes the last one, and never moves the
    /// dial the wrong way. Rounding to the nearest kilohertz on every press
    /// broke both at the steps under a kilohertz and at 2.5 kHz.
    #[test]
    fn snapping_walks_every_step_monotonically() {
        for step in [10.0, 100.0, 500.0, 1000.0, 2500.0, 5000.0, 9000.0, 10_000.0, 25_000.0] {
            for dir in [1.0, -1.0] {
                let mut hz = 7_074_321.0;
                for press in 0..6 {
                    let next = stepped_hz(hz, dir * step, true);
                    assert!(
                        (next - hz) * dir > 0.0,
                        "{step} Hz step, press {press} from {hz} went to {next}"
                    );
                    if press > 0 {
                        assert_eq!((next - hz).abs(), step, "{step} Hz step, press {press}");
                    }
                    hz = next;
                }
            }
        }
        // The two cases that used to loop.
        assert_eq!(stepped_hz(7_074_100.0, 100.0, true), 7_074_200.0);
        assert_eq!(stepped_hz(7_073_500.0, -500.0, true), 7_073_000.0);
    }

    /// Issue #260: in APRS the band buttons stopped being band buttons.
    ///
    /// APRS is one channel per region, so every band but 2 m and 70 cm had no
    /// APRS dial to offer — and the digital-mode rule filled that in with the
    /// band's default frequency and *kept the mode*, which put an IC-7610 into
    /// FM-D1 in the middle of 20 m. The mode chip stays enabled everywhere;
    /// what changes is that a band APRS is not worked in is an ordinary band
    /// change, so the band stack decides the mode.
    #[test]
    fn a_band_aprs_has_no_channel_in_is_an_ordinary_band_change() {
        for b in [Band::M160, Band::M40, Band::M20, Band::M10, Band::M6] {
            let std_hz = digi_freq_for_band(Mode::Aprs, b);
            assert_eq!(std_hz, None, "{} was given an APRS channel", b.label());
            assert_eq!(
                band_chip_dial(Mode::Aprs, b, std_hz),
                None,
                "{} kept APRS instead of changing band",
                b.label()
            );
        }

        // The bands it *is* worked in still tune to the channel and keep the
        // mode — that is the whole point of the digital-mode rule.
        for b in [Band::M2, Band::M70] {
            let std_hz = digi_freq_for_band(Mode::Aprs, b);
            assert!(std_hz.is_some(), "{} has an APRS channel", b.label());
            assert_eq!(band_chip_dial(Mode::Aprs, b, std_hz), std_hz);
        }

        // Nothing else moved. A digital mode with no convention in a band —
        // RF Paint has none anywhere — still jumps to the band and keeps the
        // mode, because it is worked across the band rather than on a channel
        // of it; and one that does have a convention still lands on it.
        let b = Band::M20;
        assert_eq!(
            band_chip_dial(Mode::RfPaint, b, digi_freq_for_band(Mode::RfPaint, b)),
            Some(b.default_entry().0),
            "RF Paint lost its band button"
        );
        assert_eq!(
            band_chip_dial(Mode::Olivia, b, digi_freq_for_band(Mode::Olivia, b)),
            Some(14_076_000.0),
            "Olivia lost its own 20 m dial"
        );
        // ...and outside the digital modes a click is a band change as before.
        assert_eq!(band_chip_dial(Mode::Lsb, Band::M20, None), None);
    }

    /// MODE is sorted into tabs by a table in the UI, apart from the
    /// serialised [`Mode::ALL`]. A mode added there and forgotten here would
    /// vanish from the menu. One tab each, but for the two a broadcast is
    /// heard in.
    #[test]
    fn every_mode_is_in_a_tab() {
        let tabbed: Vec<Mode> = MODE_TABS
            .iter()
            .flat_map(|(_, groups)| groups.iter().flat_map(|(_, modes)| modes.iter().copied()))
            .collect();
        for m in Mode::ALL {
            let n = tabbed.iter().filter(|t| **t == m).count();
            let want = if matches!(m, Mode::Am | Mode::Sam) { 2 } else { 1 };
            assert_eq!(n, want, "{} is in {n} tabs", m.label());
        }
        assert!(tabbed.iter().all(|m| Mode::ALL.contains(m)), "a tab holds an unknown mode");
        for t in ModeTab::SORTED {
            assert!(!t.groups().is_empty(), "{t:?} has no chips");
        }
    }

    /// SAM and SAM-MRC switch into SAM first, then pick the sideband.
    #[test]
    fn sam_and_sam_mrc_chips_set_the_mode_then_the_sideband() {
        use sdroxide_types::SamSideband as S;
        let sideband = |cmds: &[Command]| match cmds.last() {
            Some(Command::SetSamSideband { sideband, .. }) => Some(*sideband),
            _ => None,
        };
        let mut cmds = Vec::new();
        set_sam(Mode::Usb, true, &mut cmds);
        assert!(matches!(cmds[0], Command::SetMode { mode: Mode::Sam, .. }));
        assert_eq!(sideband(&cmds), Some(S::MrcNr));
        let mut cmds = Vec::new();
        set_sam(Mode::Sam, false, &mut cmds);
        assert_eq!(cmds.len(), 1, "already in SAM: the sideband alone");
        assert_eq!(sideband(&cmds), Some(S::Both));
    }

    /// The menu opens on the tab of the mode in use; a tab picked by hand
    /// stays while that mode does, and gives way when the mode changes.
    #[test]
    fn mode_tab_follows_the_current_mode() {
        let ctx = egui::Context::default();
        assert_eq!(mode_tab_for(&ctx, Mode::Ft8), ModeTab::WeakSignal);
        assert_eq!(mode_tab_for(&ctx, Mode::Navtex), ModeTab::Utility);
        let id = mode_tab_id(&ctx);
        ctx.data_mut(|d| d.insert_temp(id, (ModeTab::Image, Mode::Usb)));
        assert_eq!(mode_tab_for(&ctx, Mode::Usb), ModeTab::Image, "the picked tab was dropped");
        assert_eq!(mode_tab_for(&ctx, Mode::Psk), ModeTab::Keyboard, "a new mode kept the tab");
        // AM picked on Broadcast is not taken over to Voice...
        ctx.data_mut(|d| d.insert_temp(id, (ModeTab::Broadcast, Mode::Wfm)));
        assert_eq!(mode_tab_for(&ctx, Mode::Am), ModeTab::Broadcast);
        assert_eq!(mode_tab_for(&ctx, Mode::Lsb), ModeTab::Voice);
        // ...and the list of every mode stays through any of them.
        ctx.data_mut(|d| d.insert_temp(all_modes_id(), true));
        assert_eq!(mode_tab_for(&ctx, Mode::Lsb), ModeTab::All);
        assert_eq!(mode_tab_for(&ctx, Mode::Ft8), ModeTab::All);
    }

    /// With every mode shown at once, a chip from any of the groups is there
    /// to click, AM's only once.
    #[test]
    fn the_list_of_every_mode_has_them_all() {
        let (ctx, input) = desktop_ctx();
        ctx.data_mut(|d| d.insert_temp(all_modes_id(), true));
        let state = RadioState::default();
        let out = ctx.run_ui(input, |ui| {
            band_mode_menu(
                ui,
                Mode::Usb,
                &state,
                None,
                false,
                None,
                true,
                true,
                &mut ProbeRow::default(),
                &mut Vec::new(),
            );
        });
        let mut seen: Vec<String> = Vec::new();
        for s in &out.shapes {
            collect_texts(&s.shape, &mut seen);
        }
        out.drop_without_applying_deltas();
        for m in Mode::ALL {
            let n = seen.iter().filter(|t| *t == m.label()).count();
            assert_eq!(n, 1, "{} is drawn {n} times", m.label());
        }
    }

    fn collect_texts(s: &egui::Shape, into: &mut Vec<String>) {
        match s {
            egui::Shape::Text(t) => into.push(t.galley.job.text.clone()),
            egui::Shape::Vec(v) => v.iter().for_each(|s| collect_texts(s, into)),
            _ => {}
        }
    }

    /// Every chip in the menu has its line, and the line stays a line: one
    /// row of a tooltip, not a paragraph (the manual has the paragraphs).
    #[test]
    fn every_mode_chip_has_a_one_line_tip() {
        for m in Mode::ALL {
            let tip = mode_tip(m);
            assert!(!tip.is_empty() && !tip.starts_with("mode-tip-"), "{}: no tip", m.label());
            assert!(tip.chars().count() <= 72 && !tip.contains('\n'), "{}: {tip}", m.label());
        }
    }

    /// A mode chip inside a group still sets the mode, and a PROBES chip asks
    /// for its window rather than for a mode.
    #[test]
    fn grouped_chips_set_modes_and_probes_open_windows() {
        let state = RadioState::default();
        assert!(
            click_in_band_mode_menu(&state, "FT8")
                .iter()
                .any(|c| matches!(c, Command::SetMode { mode: Mode::Ft8, .. }))
        );
        assert!(
            click_in_band_mode_menu(&state, "NAVTEX")
                .iter()
                .any(|c| matches!(c, Command::SetMode { mode: Mode::Navtex, .. }))
        );

        let (ctx, input) = desktop_ctx();
        let id = mode_tab_id(&ctx);
        ctx.data_mut(|d| d.insert_temp(id, (ModeTab::Utility, Mode::Usb)));
        let mut picked = None;
        let draw = |input: egui::RawInput, picked: &mut Option<Probe>| {
            ctx.run_ui(input, |ui| {
                let mut probes = ProbeRow::default();
                let mut cmds = Vec::new();
                band_mode_menu(
                    ui,
                    Mode::Usb,
                    &state,
                    None,
                    false,
                    None,
                    true,
                    true,
                    &mut probes,
                    &mut cmds,
                );
                assert!(cmds.is_empty(), "a probe chip sent {cmds:?}");
                if probes.picked.is_some() {
                    *picked = probes.picked;
                }
            })
        };
        let first = draw(input.clone(), &mut picked);
        let label = tr!("ism-sonde-chip");
        let at = first
            .shapes
            .iter()
            .find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.pos + t.galley.rect.center().to_vec2())
                }
                _ => None,
            })
            .expect("RADIOSONDES is in the menu");
        first.drop_without_applying_deltas();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for events in [vec![egui::Event::PointerMoved(at), button(true)], vec![button(false)]] {
            draw(egui::RawInput { events, ..input.clone() }, &mut picked)
                .drop_without_applying_deltas();
        }
        assert_eq!(picked, Some(Probe::Sondes));
    }

    /// The longest menu in the program, on the smallest screens it opens on.
    ///
    /// A popup is not laid out inside a panel: egui moves one that lands off an
    /// edge, but it cannot shrink one that is simply too big for the screen —
    /// the overflow hangs off the viewport where no finger can reach it. Forty
    /// chips in three sections is well past what a phone in landscape can show,
    /// so this menu only fits because [`crate::chrome::menu_popup`] bounds it
    /// and scrolls the rest.
    #[test]
    fn the_band_menu_fits_a_phone_screen() {
        for screen in [
            egui::vec2(360.0, 800.0),  // small phone, portrait
            egui::vec2(393.0, 852.0),  // common phone, portrait
            egui::vec2(852.0, 393.0),  // and in landscape
            egui::vec2(667.0, 375.0),  // a small phone in landscape: the tightest of all
            egui::vec2(768.0, 1024.0), // tablet, for company
        ] {
            let r = band_menu_rect(screen);
            assert!(
                r.width() <= screen.x && r.height() <= screen.y,
                "{screen:?}: the band menu came out {} x {}",
                r.width(),
                r.height()
            );
            assert!(
                r.left() >= 0.0
                    && r.right() <= screen.x
                    && r.top() >= 0.0
                    && r.bottom() <= screen.y,
                "{screen:?}: the band menu spans {r:?}"
            );
        }
    }

    /// How tall the band/mode menu's body comes out on a `screen`-sized
    /// phone with `tab` open, RECENT row included, at the width the popup
    /// gives it.
    fn band_menu_body_h(screen: egui::Vec2, tab: ModeTab) -> f32 {
        let ctx = egui::Context::default();
        let tier = crate::layout::tier_for(screen, sdroxide_types::LayoutMode::Auto);
        crate::layout::set_tier(&ctx, tier);
        crate::theme::apply_metrics(&ctx, tier);
        let state = RadioState::default();
        let id = mode_tab_id(&ctx);
        ctx.data_mut(|d| d.insert_temp(id, (tab, state.rx[0].mode)));
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
            ..Default::default()
        };
        let mut h = 0.0;
        ctx.run_ui(input, |ui| {
            // The popup's own body: its width cap and its item spacing.
            let w = (screen.x - 24.0).clamp(160.0, 430.0);
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            let body = egui::Rect::from_min_size(ui.max_rect().min, egui::vec2(w, f32::INFINITY));
            ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
                crate::app::workplaces::workplace_rows(
                    ui,
                    &[],
                    (Band::M20, Mode::Usb),
                    Vfo::A,
                    &mut Vec::new(),
                );
                band_mode_menu(
                    ui,
                    state.rx[0].mode,
                    &state,
                    None,
                    false,
                    None,
                    true,
                    true,
                    &mut ProbeRow::default(),
                    &mut Vec::new(),
                );
                h = ui.min_rect().height();
            });
        })
        .drop_without_applying_deltas();
        h
    }

    /// On a phone held upright every MODE tab fits the popup without
    /// scrolling — the point of putting the modes behind tabs. The popup may
    /// grow to the bottom of an upright touch screen
    /// (`chrome::popup_max_height`); 120 pt is a generous phone top bar for
    /// the band chip to sit in.
    #[test]
    fn every_mode_tab_fits_a_portrait_phone_without_scrolling() {
        let mut over = Vec::new();
        for screen in [egui::vec2(360.0, 800.0), egui::vec2(393.0, 852.0)] {
            let room = crate::chrome::popup_max_height(
                egui::Rect::from_min_size(egui::Pos2::ZERO, screen),
                120.0,
                true,
            );
            for tab in ModeTab::SORTED {
                let h = band_menu_body_h(screen, tab);
                if h > room {
                    over.push(format!("{screen:?} {tab:?}: {h} > {room}"));
                }
            }
        }
        assert!(over.is_empty(), "taller than the popup: {over:#?}");
    }

    /// The band selector docks as a column beside the waterfall on desktop and
    /// tablet layouts, and never on a phone — where the column would leave the
    /// picture nowhere to draw, and the chip keeps its popup instead.
    #[test]
    fn the_band_selector_docks_on_desktop_layouts_only() {
        use crate::layout::Tier;
        assert!(band_dock_room(Tier::Desktop, 1600.0).is_some());
        assert!(band_dock_room(Tier::Tablet, 1024.0).is_some());
        assert!(band_dock_room(Tier::Phone, 1024.0).is_none());
    }

    /// The column never takes the waterfall below the width the undocked
    /// layout is built for, and never grows past its own maximum. The 730 pt
    /// window is the one where the FT8 QSO pane ran on under the column.
    #[test]
    fn the_docked_band_column_leaves_the_waterfall_its_width() {
        use crate::layout::Tier;
        for w in [600.0f32, 700.0, 730.0, 779.0] {
            assert_eq!(band_dock_room(Tier::Tablet, w), None, "{w} pt docks");
        }
        for w in [780.0f32, 900.0, 1024.0, 1399.0, 1920.0, 3840.0] {
            let tier = if w < 1400.0 { Tier::Tablet } else { Tier::Desktop };
            let max = band_dock_room(tier, w).expect("room to dock");
            assert!((BAND_DOCK_MIN_W..=BAND_DOCK_MAX_W).contains(&max), "{w} pt: {max} pt column");
            assert!(w - max >= BAND_DOCK_WATERFALL_MIN_W, "{w} pt leaves {} pt", w - max);
        }
    }

    /// Lay the condensed RX box's two rows out with the real widgets at
    /// desktop metrics, in every combination of the state that changes them,
    /// and check each fits the width [`rx_rows`] prices for it — including the
    /// break it picked for the chip run.
    ///
    /// The figure this replaced was a literal, and by the time the noise row
    /// had grown an ANC chip and a MONO chip it was 40 pt light. Nothing about
    /// the box said so: it drew its rows past its own right edge, pushing the
    /// TX, Display and System boxes along the row, and the System box — last
    /// on the row on a desktop layout — lost ISM and HELP over the edge of the
    /// window. The DRM chip did it again (issue #152), which is why the chips
    /// here come from [`rx_chips`] rather than from a list of their own: a
    /// chip the box does not know about cannot be drawn into it.
    #[test]
    fn the_condensed_rx_box_fits_its_rows() {
        // No front-end gain, the one stage, and the multi-stage shapes with
        // the chips that ride beside them (RX-888, HackRF, RTL-SDR).
        let shapes: [(&[&str], &[&[&str]]); 6] = [
            (&[], &[]),
            (&["Gain"], &[]),
            (&["ATT", "VGA"], &[FrontChip::RX888_VGA_RANGE.labels]),
            (&["RF"], &[FrontChip::RX888_TUNER_AGC.labels]),
            (&["LNA", "VGA"], &[FrontChip::HACKRF_AMP.labels]),
            (&["LNA", "MIX", "IF"], &[]),
        ];
        for (rail_names, front) in shapes {
            let rails: Vec<String> = rail_names.iter().map(|s| s.to_string()).collect();
            for decim in [false, true] {
                for agc_off in [false, true] {
                    // One mode from each shape of the chip run: the plain
                    // five, CW's extra BIN, and the three that bring a chip of
                    // their own.
                    for mode in [Mode::Usb, Mode::Cw, Mode::Nfm, Mode::Wfm, Mode::Drm] {
                        let (ctx, input) = desktop_ctx();
                        ctx.run_ui(input, |ui| {
                            ui.spacing_mut().item_spacing =
                                egui::vec2(MODULE_ROW_SPACING, MODULE_ROW_SPACING);
                            // The box draws its Vol and SQL rails at what it
                            // reserved for them, so the rows are laid out here
                            // at the same figure.
                            ui.spacing_mut().slider_width = LEVEL_RAIL_W;
                            let rows =
                                rx_rows(ui, &rails, front, decim, agc_off, mode, false, false);
                            let chips = rx_chips(mode, false, false);
                            let (mut vol, mut db) = (0.5f32, -88.8f32);
                            // The deepest threshold, which is the longest the
                            // readout beside the rail reads.
                            let mut sql = sdroxide_types::SQUELCH_OPEN_DB + 1.0;
                            let state = format!(
                                "rails={rails:?} decim={decim} agc_off={agc_off} mode={mode:?} \
                                 lifted={}",
                                rows.lifted
                            );
                            // Every chip at the widest label it wears, which is
                            // what the box reserved for it.
                            let draw = |ui: &mut egui::Ui, run: &[RxChip]| {
                                for c in run {
                                    if *c == RxChip::Defaults {
                                        let side = defaults_chip_side(ui);
                                        crate::chrome::chip_reset(ui, egui::vec2(side, side));
                                        continue;
                                    }
                                    crate::chrome::chip_accent(
                                        ui,
                                        false,
                                        c.width_label(),
                                        crate::theme::ALERT(),
                                        Color32::WHITE,
                                    );
                                }
                            };

                            let (row1, vol_x) = ui
                                .horizontal(|ui| {
                                    level_label(ui, VOL_ICON);
                                    let rail = crate::chrome::slider(
                                        ui,
                                        Slider::new(&mut vol, 0.0..=1.0).show_value(false),
                                    );
                                    let x = rail.rect.left() - ui.min_rect().left();
                                    for name in &rails {
                                        ui.label(name);
                                        ui.scope(|ui| {
                                            ui.spacing_mut().slider_width = STRIP_RAIL_W;
                                            crate::chrome::slider_readout(
                                                ui,
                                                value_field_w(ui, RAIL_READOUT),
                                                Slider::new(&mut db, -88.8..=0.0)
                                                    .step_by(0.1)
                                                    .fixed_decimals(1),
                                            );
                                        });
                                    }
                                    for labels in front {
                                        let widest = labels
                                            .iter()
                                            .max_by(|a, b| {
                                                crate::chrome::chip_width(ui, a, None).total_cmp(
                                                    &crate::chrome::chip_width(ui, b, None),
                                                )
                                            })
                                            .unwrap();
                                        crate::chrome::chip(ui, true, *widest);
                                    }
                                    if decim {
                                        crate::chrome::chip(ui, false, "DEC /64");
                                    }
                                    // The widest of the four AGC settings —
                                    // absent in FM and DRM, where the box draws
                                    // no AGC control (Mode::audio_agc).
                                    if mode.audio_agc() {
                                        crate::chrome::chip(ui, true, "AGC Slow");
                                        if agc_off {
                                            let mut man = sdroxide_types::MAX_MANUAL_GAIN_DB;
                                            ui.label(tr!("topbar-man"));
                                            ui.scope(|ui| {
                                                ui.spacing_mut().slider_width = STRIP_RAIL_W;
                                                crate::chrome::slider_readout(
                                                    ui,
                                                    value_field_w(ui, RAIL_READOUT),
                                                    Slider::new(
                                                        &mut man,
                                                        0.0..=sdroxide_types::MAX_MANUAL_GAIN_DB,
                                                    )
                                                    .step_by(1.0)
                                                    .fixed_decimals(0),
                                                );
                                            });
                                        }
                                    }
                                    draw(ui, &chips[..rows.lifted]);
                                    (ui.min_rect().width(), x)
                                })
                                .inner;

                            let (row2, sql_x) = ui
                                .horizontal(|ui| {
                                    level_label(ui, "SQL");
                                    let rail = crate::chrome::slider_readout(
                                        ui,
                                        sql_readout_w(ui),
                                        Slider::new(
                                            &mut sql,
                                            sdroxide_types::SQUELCH_OPEN_DB
                                                ..=sdroxide_types::SQUELCH_CLOSED_DB,
                                        )
                                        .show_value(true)
                                        .custom_formatter(|v, _| format!("{v:.0}")),
                                    );
                                    let x = rail.rect.left() - ui.min_rect().left();
                                    draw(ui, &chips[rows.lifted..]);
                                    (ui.min_rect().width(), x)
                                })
                                .inner;

                            // Vol and SQL start at one x, so at one length
                            // they end at one too (HDZ 2026-11-10).
                            assert!(
                                (vol_x - sql_x).abs() < 0.5,
                                "{state}: Vol rail starts at {vol_x}, SQL at {sql_x}"
                            );
                            let (room1, room2) = (rows.receive, rows.noise);
                            assert!(row1 <= room1 + 0.5, "{state}: row 1 took {row1} of {room1}");
                            assert!(row2 <= room2 + 0.5, "{state}: row 2 took {row2} of {room2}");
                        })
                        .drop_without_applying_deltas();
                    }
                }
            }
        }
    }

    /// Every mode keeps room for the reset chip, at the end of the run. It
    /// comes and goes under the operator's own clicks; drawn after the run
    /// instead of in it, it was never priced, and appearing it ran the noise
    /// row past the box's edge and pushed the boxes after it off the window.
    #[test]
    fn every_mode_keeps_room_for_the_defaults_chip() {
        for mode in Mode::ALL {
            assert_eq!(rx_chips(mode, false, false).last(), Some(&RxChip::Defaults), "{mode:?}");
        }
    }

    #[test]
    fn the_readout_stays_at_ten_columns_for_an_ordinary_station() {
        // No range past 10 GHz, no converter, dial on HF / VHF / 23 cm.
        assert_eq!(readout_digit_count(false, 0.0, 14_074_000.0), freq_display::DIGITS);
        assert_eq!(readout_digit_count(false, 0.0, 1_296_000_000.0), freq_display::DIGITS);
        // A 13 cm transverter (~2.256 GHz offset) is the nearest converter
        // below a 3 cm one and must not trip the extra column.
        assert_eq!(
            readout_digit_count(false, -2_256_000_000.0, 144_000_000.0),
            freq_display::DIGITS
        );
    }

    #[test]
    fn a_qo100_converter_offset_earns_the_eleventh_column_before_the_dial_moves() {
        // A QO-100 LNB down-converts by 9.75 GHz — short of 10 GHz, which is
        // why the cut is 9e9 — while the dial is still parked on HF and the
        // driver may publish no ranges at all. The column has to be there
        // already, or it appears mid-digit the moment the operator tunes up.
        assert_eq!(
            readout_digit_count(false, -9_750_000_000.0, 14_074_000.0),
            freq_display::DIGITS_EXT
        );
        // A 10 GHz-LO LNB (some 3 cm setups) too.
        assert_eq!(
            readout_digit_count(false, -10_000_000_000.0, 14_074_000.0),
            freq_display::DIGITS_EXT
        );
    }

    #[test]
    fn a_dial_at_the_beacon_earns_the_column_on_its_own() {
        // A wideband front end tuned straight to 10489.750 MHz, no converter —
        // the exact reading the extra column exists to keep from truncating.
        assert_eq!(readout_digit_count(false, 0.0, 10_489_750_000.0), freq_display::DIGITS_EXT);
    }

    #[test]
    fn a_published_range_reaching_10_ghz_is_enough_by_itself() {
        assert_eq!(readout_digit_count(true, 0.0, 14_074_000.0), freq_display::DIGITS_EXT);
    }
}
