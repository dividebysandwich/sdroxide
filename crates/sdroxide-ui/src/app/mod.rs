//! The main window's application state and its behaviour.
//!
//! [`SdroxideApp`] is one large struct — everything the window draws is a
//! function of it, and egui redraws all of it every frame — so splitting the
//! state up would only scatter it. What *is* split is the behaviour: this
//! module holds the state and its constructor, and each submodule holds the
//! `impl SdroxideApp` methods for one part of the window:
//!
//! - [`frame`] — the per-frame loop: drain engine events, lay the window out.
//! - [`top_bar`] — the control strip along the top (VFO, filter, TX, display).
//! - [`spectrum`] — panadapter/waterfall config and the overlays drawn on it.
//! - [`panels`] — the bottom panel, one submodule per operating mode.
//! - [`settings`] — the Settings dialog, one submodule per tab.
//! - [`spots`], [`logbook`], [`awards`], [`net`] — the network cockpit.
//! - [`windows`], [`solar`] — the remaining overlays and the 3D view's feed.
//! - [`persist`], [`util`] — on-disk state and small shared helpers.
//!
//! Submodules are descendants of this one, so they reach the private fields
//! below directly; what they expose *to each other* is marked
//! `pub(in crate::app)`, which is as wide as anything here ever gets.

/// ADS-B SETUP → Range log: setups and their days.
#[cfg(not(target_arch = "wasm32"))]
mod adsb_range_tab;
pub(in crate::app) mod alerts;
mod amp;
pub(in crate::app) mod awards;
pub(in crate::app) mod bands;
pub(in crate::app) mod checkup;
pub(in crate::app) mod drm;
mod duo_power;
pub(in crate::app) mod frame;
pub(in crate::app) mod grid_tracker;
pub(in crate::app) mod hd;
pub(in crate::app) mod hfdl;
pub(in crate::app) mod ism;
pub(in crate::app) mod logbook;
pub(in crate::app) mod mean;
pub(in crate::app) mod morse;
pub(in crate::app) mod net;
pub(in crate::app) mod palette;
pub(in crate::app) mod panels;
pub(crate) mod persist;
pub(in crate::app) mod playback;
pub(in crate::app) mod publicsdr;
pub(in crate::app) mod qo100;
pub(in crate::app) mod rds;
/// Scanner → PANO: the full-band strip recorded into SQLite.
#[cfg(not(target_arch = "wasm32"))]
mod recorder_tab;
pub(in crate::app) mod sat;
pub(in crate::app) mod save_text;
pub(in crate::app) mod scanner;
pub(in crate::app) mod settings;
pub(in crate::app) mod solar;
pub(in crate::app) mod sonde;
pub(in crate::app) mod sonde_card;
pub(in crate::app) mod spectrum;
pub(in crate::app) mod speech;
pub(in crate::app) mod spots;
pub(in crate::app) mod top_bar;
pub(in crate::app) mod tx_audio;
pub(in crate::app) mod undocked;
pub(crate) mod util;
pub(in crate::app) mod welcome;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod window_fit_tests;
pub(in crate::app) mod windows;
pub(in crate::app) mod winlink;
pub(in crate::app) mod workplaces;
pub(in crate::app) mod wxsat;

use crate::i18n::tr;
use std::sync::{Arc, Mutex};

use eframe::egui;
use sdroxide_types::{
    AudioDevices, CallsignInfo, Decode, DeviceCaps, DigiStatus, MemoryChannel, MemoryFolder,
    Meters, Mode, NetworkConfig, QsoRecord, RadioController, RadioState, SkimmerSpot,
    SpectrumConfig, SpectrumFrame, Spot, UploadTarget,
};

use crate::view::ViewState;
use crate::waterfall_gpu;
use crate::widgets::spectrum_view;

use self::logbook::LogEditForm;
use self::panels::fsq::fsq_load_contacts;
use self::panels::rf_paint::RfPaintUi;
use self::panels::sstv::SstvUi;
use self::persist::{
    load_alerts_settings, load_broadcast_stations, load_filter_presets, load_hfdl_channels,
    load_morse_progress, load_qso_log, load_speech_settings, load_ui_settings,
};
use self::settings::servers::TciServerStatus;
use self::settings::{SatEditState, SettingsTab, TestOutcome};

/// What a greyed-out transmit control says on hover.
///
/// Every operating panel has one, and a disabled button with no explanation
/// reads as a broken one — the reason it is dead is a property of the radio,
/// not of the panel, so it is worded once here rather than per mode.
const RX_ONLY_HINT: &str = "This radio can only receive — it has no transmitter to key.";

/// How long after a connection drops the first redial goes out, in seconds.
/// Short enough that a station restarting is a blink; long enough that the
/// socket the far end has just closed is properly gone.
pub(in crate::app) const RETRY_MIN_S: f64 = 1.0;

/// The longest the wait between redials grows to. A station that is off for the
/// evening is checked twice a minute, which costs nothing and still has the
/// radio back within half a minute of it coming up.
pub(in crate::app) const RETRY_MAX_S: f64 = 30.0;

/// Attach [`RX_ONLY_HINT`] to a control greyed *because* this radio cannot
/// transmit.
///
/// Only then: several of these controls are also greyed for reasons of their
/// own — no station selected, nothing composed yet, an over already running —
/// and naming the receiver there would be the wrong answer to "why can't I
/// press this". `tx_ok` is [`SdroxideApp::tx_capable`] at the call site.
pub(in crate::app) fn rx_only_hint(resp: egui::Response, tx_ok: bool) -> egui::Response {
    if tx_ok { resp } else { resp.on_disabled_hover_text(RX_ONLY_HINT) }
}

/// Draw a control that puts this station on the air: as `add` draws it on a
/// transceiver, greyed out and explaining itself on a receiver.
///
/// For the controls whose only condition is that there *is* a transmitter. One
/// that is also greyed for a reason of its own keeps its own
/// `add_enabled_ui` and passes the response through [`rx_only_hint`], so the
/// two reasons do not end up wearing each other's explanation.
pub(in crate::app) fn tx_gated(
    ui: &mut egui::Ui,
    tx_ok: bool,
    add: impl FnOnce(&mut egui::Ui) -> egui::Response,
) -> egui::Response {
    rx_only_hint(ui.add_enabled_ui(tx_ok, add).inner, tx_ok)
}

pub struct SdroxideApp {
    ctrl: Box<dyn RadioController>,
    caps: Option<DeviceCaps>,
    state: RadioState,
    /// Latest spectrum frame, shared with the GPU waterfall callback — the Arc
    /// makes the per-repaint handoff a refcount bump instead of a bins clone.
    frame: Option<std::sync::Arc<SpectrumFrame>>,
    /// The S/N guide's accumulated mean, while it is on.
    snr_grid: Option<crate::mean_spectrum::MeanGrid>,
    /// The S/N guide as last computed, for the spectrum widget.
    snr_last: Option<std::sync::Arc<crate::mean_spectrum::Guide>>,
    /// LABELS BY S/N: each spot's label decision and fade, see
    /// [`crate::app::spectrum::SnrLabels`].
    snr_labels: std::cell::RefCell<crate::app::spectrum::SnrLabels>,
    /// The catalogues LABELS BY S/N offers beyond the broadcast list, read
    /// once when it first needs them: the whole EiBi schedule, and Aoki's
    /// list (`Err` says why there is none: not imported, unreadable).
    catalog_schedule: Option<std::sync::Arc<Vec<sdroxide_types::BroadcastStation>>>,
    catalog_aoki: Option<Result<std::sync::Arc<Vec<crate::catalogs::AokiEntry>>, String>>,
    /// [`crate::catalogs::imports`] when Aoki's list was last read.
    catalog_imports: u64,
    /// Latest full-band frame, from a direct-sampling front end that can see far
    /// more than the IQ it delivers. `None` on every other backend, which is
    /// also how the UI decides whether to offer the strip at all.
    wide_frame: Option<std::sync::Arc<SpectrumFrame>>,
    /// The S/N and SK means over the full-band strip, kept while either line
    /// is on (see `wide_guide_note_frame`).
    wide_grid: Option<crate::mean_spectrum::MeanGrid>,
    wide_guide: Option<std::sync::Arc<crate::mean_spectrum::Guide>>,
    /// Scrolling history behind the full-band strip.
    wide_wf: crate::widgets::wide_spectrum::WideWaterfall,
    /// The strip's recorder and its inventory (Scanner → PANO).
    #[cfg(not(target_arch = "wasm32"))]
    rec_tab: recorder_tab::RecTab,
    meters: Option<Meters>,
    /// The last SWR the radio reported while on the air — kept after the over
    /// ends, so the tune box can still show what the antenna was matched to.
    /// Cleared when a different radio is connected.
    last_swr: Option<f32>,
    /// The ELAD receive socket the XVTR chip moved off when it was lit, so
    /// putting the chip out puts the receiver back where it was.
    xvtr_prev_ant: Option<String>,
    memories: Vec<MemoryChannel>,
    mem_folders: Vec<MemoryFolder>,
    /// The scanner's settings, mirrored from the engine and edited in place —
    /// the whole struct goes back on any change, the way the skimmer's does.
    scanner: sdroxide_types::ScannerConfig,
    view: ViewState,
    peaks: spectrum_view::PeakHold,
    /// UI-side smoothing for the spectrum *line* (waterfall stays un-averaged).
    spec_smooth: spectrum_view::SpectrumSmooth,
    error: Option<String>,
    /// When to redial the connection that produced [`Self::error`], and how
    /// long the wait before the one after that.
    ///
    /// A link that drops comes back by itself. It used to sit on a button, and
    /// the button is the wrong shape for what actually goes wrong out there: a
    /// station restarting, a laptop's Wi-Fi handing over, a Windows socket
    /// answering a timed-out read with an errno that ends the thread (issue
    /// #188) — all of them are over in seconds, and none of them is a decision
    /// anybody needs to be asked for. Nor is there anybody to ask on the tabs
    /// behind the one on screen, which is most of a station's radios.
    ///
    /// The wait doubles up to [`RETRY_MAX_S`] while the far end stays down, so
    /// a server that is off for the evening is not dialled sixty times a
    /// minute, and goes back to [`RETRY_MIN_S`] the moment a session is
    /// accepted. `None` means nothing is armed — either there is no error, or
    /// this controller has no connection to redial.
    retry_at: Option<f64>,
    retry_backoff: f64,
    /// The redial is held rather than armed: the connection was refused for a
    /// certificate nothing trusts, and dialling again would only be refused
    /// again. Released by the operator trusting it — here, or on another tab
    /// of the same station — or pressing Reconnect. See [`Self::arm_retry`].
    cert_hold: bool,
    /// Persistent, non-fatal operator notice (e.g. radio audio input
    /// unavailable / mono card selected for IQ). Shown as a warning banner.
    radio_notice: Option<String>,
    /// A newer release published on sdroxide.com — the version string
    /// itself. Set at most once, when the startup check lands; drawn in the
    /// notice banner's clothes above the panadapter, with a Dismiss that also
    /// remembers the version so the banner returns only for the next release.
    update_notice: Option<String>,
    /// The startup version check still in flight, if there is one.
    update_fetch: Option<std::sync::mpsc::Receiver<String>>,
    sent_cfg: Option<SpectrumConfig>,
    /// When `sent_cfg` last changed the floor or ceiling, on the UI clock.
    levels_sent_at: f64,
    /// The last floor shift a frame told of — see [`App::floor_shift_db`].
    floor_shift: std::cell::Cell<f32>,
    /// What the engine was last told about a hole in the picture
    /// ([`Command::SetViewUncovered`]); `None` until the first frame.
    sent_uncovered: Option<bool>,
    desired_cfg: Option<SpectrumConfig>,
    desired_at: f64,
    /// What this machine's renderer will carry, gathered once when the window
    /// opened. `None` where there is no wgpu at all (a headless test), which
    /// reads as "the width sdroxide has always drawn".
    display_class: Option<waterfall_gpu::DisplayClass>,
    /// The display's pixels per egui point, as of the last panadapter draw.
    ///
    /// Kept because the row rate asked of the engine has to carry it — the
    /// waterfall stores one line per device pixel — and the config is built
    /// outside the frame that measures it.
    wf_row_scale: f32,
    /// The widest the panadapter has been this session, in *device pixels*.
    ///
    /// Only ever grows. A window dragged narrower keeps the detail it had,
    /// because re-cutting the frame costs the waterfall its scrollback and buys
    /// back nothing but bandwidth — where a window dragged wider is the
    /// operator moving onto the screen they bought this for. It also keeps the
    /// width from thrashing against `cfg_still_good` while a window is resized.
    panadapter_px: u32,
    /// The visible span last handed to the skimmers, the one waiting to be, and
    /// when it settled. Separate from `sent_cfg` because the spectrum viewport
    /// carries deliberate slack and this must not.
    sent_skim_view: Option<(f64, f64)>,
    desired_skim_view: Option<(f64, f64)>,
    desired_skim_view_at: f64,
    /// Auto-fit's timers and the view it last measured — what keeps the
    /// floor/ceiling fitted while the FIT chip is lit.
    fit: spectrum::AutoFit,
    /// The (mode, dial, front-end centre) the digital sub-band view was last
    /// fitted for. In the free-roaming digital modes (everything but
    /// FT8/FT4/JS8/WSPR) the fit is applied only when this changes, so zoom/pan
    /// survive between frames.
    ///
    /// The centre is in here because a fit is only meaningful inside the span
    /// the front end is actually on, and the panadapter clamps it to that span.
    /// The first frame after startup is drawn before the engine's real state
    /// has arrived, so a window fitted then is clamped into the *default*
    /// span and is left stranded when the real one turns up — which is exactly
    /// what APRS does, being the one mode that moves the dial by itself.
    digi_view_fit: Option<(Mode, f64, f64)>,
    /// egui time of the last received spectrum frame, for stall detection.
    last_spectrum_at: f64,
    /// Waterfall time-scroll state: wall-clock (UTC secs) of the last tick and
    /// the carried fractional row, so the scroll rate is exact and independent
    /// of the frame rate (keeps the waterfall and time gridlines in lockstep).
    wf_last_now: f64,
    wf_row_accum: f32,
    /// The wall-clock time the waterfall's newest row stands for. Tracks the
    /// clock while rows are being appended and holds still while they are not
    /// (a switched-off radio, a stalled stream), so the time gridlines stay
    /// pinned to the rows they label instead of sliding over a frozen picture.
    wf_now_pin: f64,
    /// Cached spectrum polylines (recomputed only when frame/view/rect change).
    trace_cache: spectrum_view::TraceCache,
    /// The spectra behind the 3D surface, when the SPEC popup's 3D chip is lit
    /// — the panadapter's only piece of history that is not the waterfall's.
    spec3d: crate::widgets::spectrum3d::Surface,
    /// Switchable sound devices, queried once each time the settings dialog
    /// opens (cpal enumeration is too slow for per-frame).
    audio_devices: Option<AudioDevices>,
    audio_devices_queried: bool,
    /// Whether the build *the radio is attached to* can drive SoapySDR — that
    /// interface is offered only when it can. Answered by
    /// [`sdroxide_types::DeviceProbe::Host`], so on a remote client this is the
    /// server's answer and not this screen's.
    soapy_supported: bool,
    /// The sound cards on the radio's machine, for the CAT / Audio interface:
    /// (inputs, outputs). Distinct from `audio_devices`, which is *this*
    /// screen's speaker and microphone — the two are the same list only when
    /// the radio is on this machine. `None` until asked for.
    radio_audio_devices: Option<(Vec<String>, Vec<String>)>,
    /// Whether the far end answers device questions at all. False only after it
    /// has said so ([`sdroxide_types::ProbeAnswer::Unsupported`]), which greys
    /// out the controls that ask rather than leaving them to look broken.
    probes_answered: bool,
    /// Device questions asked of another machine and not yet answered, and when
    /// to stop waiting. The discovery controls are disabled meanwhile, so a
    /// press that has crossed the network is visibly in flight instead of
    /// looking like it did nothing.
    probe_waiting: u32,
    probe_wait_until: f64,
    /// Settings dialog: current tab, plus the radio-backend config + serial
    /// ports loaded once on open (edited live, persisted on change).
    ///
    /// The tab is deliberately session-only — reopening the dialog returns to
    /// wherever you last were, but a restart starts again at General, so it is
    /// never written to storage in [`eframe::App::save`].
    settings_tab: SettingsTab,
    /// The name being typed in the Profiles tab's save box. Owned on the app
    /// because the dialog lives across taps of the tab bar, and a half-typed
    /// name is not a setting.
    profile_name_edit: String,
    /// The station's saved profile names (issue #197), announced by the engine
    /// at start and after every save/apply/delete. Only the names — the
    /// profiles themselves stay with the radio's other remembered files.
    ///
    /// Empty until the announcement arrives — at connect, for a remote or
    /// browser client, which the server replays it to.
    profiles: Vec<String>,
    /// A profile was put on from this screen and the engine has not answered
    /// yet. Its answer — the profile list, announced once the apply is done —
    /// clears [`Self::digi_cfg_seeded`], so the editable digital settings
    /// re-seed from the next status, which the engine can only send after the
    /// apply, and the next edit cannot put the old callsign back.
    profile_apply_pending: bool,
    /// Which logging service the Uploads tab's own strip is showing. Session-only
    /// for the same reason as `settings_tab`: it is where the operator happens to
    /// be in the dialog, not a setting.
    settings_upload_tab: sdroxide_types::UploadTarget,
    /// Display preferences (frame rate, waterfall + spectrum speed), loaded from
    /// config at startup, edited in the UI tab, persisted on change.
    ui_settings: sdroxide_types::UiSettings,
    /// The theme and chrome styles last written into the egui context, so the
    /// top-of-frame check in `frame.rs` can re-apply the visuals the moment
    /// the settings dialog changes any of them — no restart.
    applied_look:
        (sdroxide_types::UiTheme, sdroxide_types::ChromeStyle, sdroxide_types::ChromeStyle),
    /// The interface font size last written into the context as its zoom
    /// factor, for the same reason — and so the zoom is left alone in between,
    /// where it belongs to egui's own ctrl+plus / ctrl+minus.
    applied_ui_font: sdroxide_types::FontSize,
    /// The interface language last loaded, for the same reason: the picker in
    /// the UI tab takes effect on the next frame. Per tab like the look, so a
    /// second tab holding the setting from before the change does not switch
    /// the whole window back.
    applied_language: sdroxide_types::UiLanguage,
    /// The waterfall interpolation this tab last agreed with the other tabs
    /// on (`theme::waterfall_smooth`). A copy that differs from it was changed
    /// here, by the UI tab or the FFT popup; a shared value that differs was
    /// changed in another tab.
    applied_smooth: bool,
    /// The shared flat-map style this tab last synchronized.
    applied_map_relief: bool,
    /// Spoken announcements: the state machine that decides what to say, and
    /// the synthesizer that says it. Always present — switched off, it holds a
    /// null sink and costs a comparison per event.
    speech: speech::SpeechRuntime,
    /// Voices found on disk, listed when the settings dialog opens.
    speech_voices: Vec<String>,
    /// Audible alerts: played over a separate output, so they are heard even
    /// when the radio audio is somewhere else. Always present — switched off,
    /// the sink is closed and the cost is a boolean per decode batch. One for
    /// the whole station: every radio tab holds the same one.
    alerts: alerts::AlertRuntime,
    radio_cfg: Option<sdroxide_types::RadioConfig>,
    /// The SDRplay rate the IF chip left when it went to the low IF from a
    /// span wider than the low IF reaches, so the click back to IF 0 can
    /// return to it. Held for the session only; the SR chip clears it.
    sdrplay_wide_rate_hz: Option<f64>,
    /// The config of the radio lent to this one as its panadapter receiver,
    /// by id: its diversity filter is the one this radio's DIV box drives
    /// (#637). Loaded once per lender rather than every frame.
    div_lender: Option<(u32, sdroxide_types::RadioConfig)>,
    /// The converter offset being typed on the Radio tab, in Hz. Held apart
    /// from `radio_cfg` because every other field on that tab is written to
    /// `radio.json` as it is typed, and the engine rereads that file whenever it
    /// reopens the radio — so a half-typed `125000000` would arrive as an offset
    /// of 12 Hz. This one lands only on Apply. `None` = not being edited.
    converter_edit_hz: Option<f64>,
    /// The RX and TX tuning ranges being typed on the Radio tab, as the
    /// operator's megahertz text. Buffered until Apply for the same reason as
    /// `converter_edit_hz`, and kept as text so a half-typed range is only ever
    /// a half-typed range and never a limit the radio is briefly held to.
    /// `None` = not being edited.
    range_edit: Option<(String, String)>,
    /// Where this radio's antenna is, being edited on the Radio tab. Buffered
    /// until Apply for the same reason as the two above: it decides the square
    /// every reception report goes out under, and a locator half-typed into
    /// `radio.json` would be a square somewhere else entirely. `None` = not
    /// being edited.
    rx_site_edit: Option<sdroxide_types::RxSite>,
    serial_ports: Vec<String>,
    /// HPSDR devices found by the last "Discover" scan in the settings dialog.
    hpsdr_devices: Vec<sdroxide_types::HpsdrDevice>,
    rtlsdr_devices: Vec<sdroxide_types::RtlSdrDevice>,
    rx888_devices: Vec<sdroxide_types::Rx888Device>,
    /// Airspy HF+ receivers found on the last Rescan.
    airspyhf_devices: Vec<sdroxide_types::AirspyHfDevice>,
    elad_devices: Vec<sdroxide_types::EladDevice>,
    lime_devices: Vec<sdroxide_types::LimeDevice>,
    airspy_devices: Vec<sdroxide_types::AirspyDevice>,
    /// HydraSDR RFOne receivers found on the last Rescan.
    hydrasdr_devices: Vec<sdroxide_types::HydraSdrDevice>,
    hackrf_devices: Vec<sdroxide_types::HackRfDevice>,
    /// RSPs the SDRplay API service reported on the last Rescan.
    sdrplay_devices: Vec<sdroxide_types::SdrPlayDevice>,
    /// Fobos SDRs found on the last Rescan.
    fobos_devices: Vec<sdroxide_types::FobosDevice>,
    /// Perseus receivers found on the last Rescan, by ordinal.
    perseus_devices: Vec<sdroxide_types::PerseusDevice>,
    /// The interface whose device list was last asked for, so switching to
    /// another one inside the open dialog asks for that one's — once, not
    /// every frame. `None` while the dialog is shut.
    iface_probed: Option<sdroxide_types::Backend>,
    /// SoapySDR devices from the last enumeration (dialog-open on the SoapySDR
    /// interface, or Rescan). `None` = not enumerated yet, which is a different
    /// thing from "enumerated and found nothing".
    soapy_devices: Option<Vec<sdroxide_types::SoapyDeviceInfo>>,
    /// Result of the last TCI "Test connection" (Ok summary / Err message), or
    /// [`TestOutcome::Waiting`] while the machine with the radio on it is still
    /// answering.
    tci_test_result: Option<TestOutcome>,
    icomnet_test_result: Option<TestOutcome>,
    spyserver_test_result: Option<TestOutcome>,
    kiwi_test_result: Option<TestOutcome>,
    /// The public-SDR directories, once the machine with the radio on it has
    /// answered. `None` until then, which is what the browse window shows a
    /// "fetching" line for; `Some` but empty means the fetch really did come
    /// back with nothing.
    public_sdrs: Option<sdroxide_types::PublicSdrDirectory>,
    show_public_sdrs: bool,
    /// Asked once per opening of the window, so reopening it after an hour does
    /// not go on showing an hour-old list.
    public_sdrs_asked: bool,
    public_sdr_search: String,
    /// Indexed by `PublicSdrNetwork::ALL`, positionally.
    public_sdr_nets_shown: [bool; sdroxide_types::PublicSdrNetwork::ALL.len()],
    public_sdr_free_only: bool,
    public_sdr_in_band: bool,
    /// Take a SpyServer in its VFO+FFT shape rather than wideband. No effect on
    /// a KiwiSDR, which has only one shape.
    public_sdr_low_bw: bool,
    /// The window shows the map rather than the list.
    // Why: HDZ 2026-11-04: "eine Karte für die SDR-Stationen dran machen".
    public_sdr_map: bool,
    /// The map's view and the receivers a click on it picked.
    public_sdr_map_state: crate::publicsdr_map::PublicSdrMapState,
    /// When `on_public_sdr` last asked the controller, and its answer.
    on_public_sdr_cache: std::cell::Cell<(f64, bool)>,
    /// FlexRadios found by the last SmartSDR "Discover" listen.
    smartsdr_devices: Vec<sdroxide_types::SmartSdrDevice>,
    /// Result of the last SmartSDR "Test connection".
    smartsdr_test_result: Option<TestOutcome>,
    /// PlutoSDRs found by the last "Discover" (mDNS plus the gadget address).
    pluto_devices: Vec<sdroxide_types::PlutoDevice>,
    /// Result of the last PlutoSDR "Test connection".
    pluto_test_result: Option<TestOutcome>,
    seen_first_state: bool,
    /// The decimations this screen's DEC chip has asked for and not yet seen
    /// land. A change it did not ask for — `L SPECTRUM_SPAN` over rigctl,
    /// another client — refits the view to the whole new span; one it did ask
    /// for keeps the operator's zoom, as before. See `DecimAsks` and
    /// `refit_on_outside_span_change` in `spectrum.rs`.
    decim_asks: spectrum::DecimAsks,
    show_memories: bool,
    /// The RDS window. Opened from the RDS chip in the receive menu, which only
    /// appears on WFM.
    show_rds: bool,
    /// The DRM window's open state, and the latest snapshot from the decoder.
    /// A whole snapshot each time — unlike RDS there is no delta inside it.
    show_drm: bool,
    drm: Option<sdroxide_types::DrmStatus>,
    /// Which logical channel's constellation the window is showing.
    drm_channel: sdroxide_types::DrmChannel,
    /// The constellation request last sent to the engine, so the command only
    /// goes when it actually changes — the decoder only reads the cells back
    /// while somebody is watching them.
    drm_const_req: Option<sdroxide_types::DrmChannel>,
    /// Signal quality over the last minute as (SNR, MER) pairs, accumulated
    /// here from the status stream rather than sent: the engine would be
    /// resending the same history several times a second to say one new thing.
    drm_history: std::collections::VecDeque<(f32, f32)>,
    /// The HD Radio window's open state, and the latest snapshot from the
    /// decoder. A whole snapshot each time, like DRM.
    show_hd: bool,
    hd: Option<sdroxide_types::HdRadioStatus>,
    /// Lower and upper sideband MER over the last minute, as (lower, upper)
    /// dB pairs, accumulated here from the status stream rather than sent.
    hd_history: std::collections::VecDeque<(f32, f32)>,
    /// Which half of the RDS window is showing.
    rds_tab: rds::RdsTab,
    /// The station picture from the engine's RDS decoder, minus the group log —
    /// that arrives as a delta and is accumulated into `rds_log`.
    rds: Option<sdroxide_types::RdsData>,
    /// The diagnostics log, oldest first, capped at [`rds::RDS_LOG_ROWS`].
    rds_log: std::collections::VecDeque<sdroxide_types::RdsGroupLog>,
    /// Absolute index the next group in `rds_log` should have, so a batch that
    /// was dropped between here and the engine shows as a gap rather than
    /// silently closing up.
    rds_next_seq: u64,
    show_scanner: bool,
    /// The ISM decoder window, opened from the ISM chip in the system row.
    show_ism: bool,
    /// Every 868 MHz device the engine has heard, newest first. A whole-table
    /// snapshot from the engine, so this is replaced rather than merged.
    ism_reports: Vec<sdroxide_types::IsmReport>,
    /// Where the decoder is listening and what its gates are seeing.
    ism_status: Option<sdroxide_types::IsmStatus>,
    /// How the device list is ordered, and which way round.
    ism_sort: ism::IsmSort,
    ism_sort_desc: bool,
    /// The receive ledger's book: every source the rtl_433 lane has filed a
    /// burst under, identified or putative, by id — accumulated from the
    /// deltas in `IsmStatus` (see [`sdroxide_types::IsmLedger`]).
    ism_sources: std::collections::BTreeMap<u32, sdroxide_types::IsmSource>,
    /// Each source's bursts, newest first, capped at [`ism::MSGS_PER_SOURCE`].
    ism_msgs: std::collections::HashMap<u32, std::collections::VecDeque<sdroxide_types::IsmBurst>>,
    /// The engine's clear counter for the book this window holds
    /// ([`sdroxide_types::IsmLedger::epoch`]); `None` before the first status.
    ism_book_epoch: Option<u32>,
    /// Putative sources whose keying could not be read are listed too.
    ism_show_unread: bool,
    /// Rows unfolded in the device list: `d<id>` for a device-table row, `s<id>`
    /// for a putative source.
    ism_open: std::collections::HashSet<String>,
    /// Waterfall labels for identified devices, and for putative sources.
    ism_show_known: bool,
    ism_show_unknown: bool,
    /// The QO-100 beacon decoder's live status — lock state, measured
    /// frequency offset, decoded telemetry — as last reported by the engine.
    /// `None` until the decoder has been enabled at least once this session.
    qo100_status: Option<sdroxide_types::Qo100Status>,
    /// The beacon receiver's own spectrum and when it arrived, for the strip.
    qo100_frame: Option<(Arc<sdroxide_types::SpectrumFrame>, f64)>,
    /// The HFDL ground-network decoder's live status — level, decode count and
    /// the rolling decode log — as last reported by the engine. `None` until
    /// the decoder has been enabled at least once this session.
    hfdl_status: Option<sdroxide_types::HfdlStatus>,
    /// HFDL: the aircraft plot table and the map's pan/zoom and selection. Its
    /// own table rather than the decode log's, so an aircraft stays on the map
    /// after its earliest decodes have scrolled out of the log.
    hfdl_map: crate::hfdl_map::HfdlMapState,
    /// HFDL: filter for the decode log; matches a kind, a ground station or the
    /// payload details.
    hfdl_filter: String,
    /// The operator's own HFDL channels, in kHz (`hfdl_channels.json`) — the
    /// busy assigned frequencies that are not in the published plan, drawn as
    /// one-click chips beside it in the HFDL panel.
    hfdl_channels: Vec<u32>,
    /// HFDL: the band whose channels the chip row shows, when the operator has
    /// picked one other than the dial's; and the dial's band last frame, so a
    /// retune to another band brings the row with it.
    hfdl_band_shown: Option<u32>,
    hfdl_band_seen: u32,
    /// HFDL: the feeds being edited while their popup is open (the station id
    /// is typed into this, and sent when the field is left).
    hfdl_outputs_edit: Option<sdroxide_types::HfdlOutputs>,
    /// ...and the JSON targets as typed, `host:port, host:port`.
    hfdl_json_draft: Option<String>,
    /// The operator's own filter presets (`filter_presets.json`), each in
    /// place of one of a mode's built-in chips in the BW popup.
    filter_presets: Vec<sdroxide_types::CustomFilterPreset>,
    /// The filter preset being edited in the BW popup after a right-click on
    /// its chip, if any.
    preset_edit: Option<top_bar::PresetEdit>,
    show_settings: bool,
    /// Scroll the Settings window back to its tab bar on the frame it opens.
    /// The window's scroll offset is egui memory, which outlives both the
    /// dialog and the process — without this, a restart shows wherever the
    /// operator last scrolled to, with the tabs off the top of the window.
    settings_scroll_top: bool,
    /// Voice keyer: the engine's slot list and what it is doing, the window's
    /// open state, and the one slot label being typed into (only the focused
    /// row is UI-owned, so the status echo can't fight the keyboard).
    voice: sdroxide_types::VoiceStatus,
    show_voice: bool,
    voice_name_edit: Option<(usize, String)>,
    /// The TX Audio window (the transmit voice chain) and its own state.
    tx_audio: tx_audio::TxAudioUi,
    /// When the band/mode, FFT and skimmer popups opened (egui time), for their
    /// auto-fade.
    mode_popup_since: Option<f64>,
    fft_popup_since: Option<f64>,
    skimmer_popup_since: Option<f64>,
    /// Fade clock for the SPEC popup's layer chips, like `skimmer_popup_since`.
    layers_popup_since: Option<f64>,
    /// Fade clock for the sub-audible tone popup, like `skimmer_popup_since`.
    tone_popup_since: Option<f64>,
    /// Fade clock for the noise-reduction picker, like `tone_popup_since`.
    /// Which NAVTEX message the reading pane is showing, or `None` for the one
    /// arriving.
    navtex_open: Option<usize>,
    nr_popup_since: Option<f64>,
    rec_popup_since: Option<f64>,
    /// Fade clock for the CW peak (APF) popup, like `tone_popup_since`.
    apf_popup_since: Option<f64>,
    /// When the running MP3 recording should stop, Unix UTC seconds, and the
    /// preset in **seconds** that asked for it — armed by the REC popup's
    /// "quick clip" and "stop after" chips. UI-owned: the engine's
    /// [`sdroxide_types::Command::SetRecording`] carries no deadline, so this
    /// is a per-tab timer ticked once a frame rather than a setting, and it
    /// does not survive a restart — which is fine for a "this over"
    /// convenience (issue #520). Cleared when the recording stops for any
    /// reason.
    ///
    /// The preset is carried rather than worked back out of the deadline
    /// because the remaining time does not identify it: a quarter of an hour
    /// left is a quarter of an hour left whether the operator asked for 15
    /// minutes or is most of the way through 90, and the chip that reads as
    /// armed has to be the one they pressed. Seconds rather than minutes
    /// because a quick clip is 30 s long.
    recording_stop_at: Option<(i64, u16)>,
    /// A quick clip asked for while no recording was running, `(asked_at,
    /// secs)`, waiting for the recorder to actually start.
    ///
    /// A clip's deadline cannot be armed at the press: the timer tick drops
    /// any deadline whose recording is not running, so an early deadline
    /// would be cleared on the next frame before the start took. The request
    /// rides here instead and is armed the first frame the recording is seen
    /// running — measured from that frame, so the clip is a full span — or
    /// dropped if the start never takes. See
    /// [`Self::poll_recording_timer`].
    rec_clip: Option<(i64, u16)>,
    /// The silence auto-split hold, in seconds, or `None` when it is off.
    ///
    /// While armed, the MP3 recording follows the receiver's squelch: a file
    /// starts when the squelch opens and the one running is closed after this
    /// many seconds of silence, so a session of many transmissions becomes one
    /// stamped file each rather than one file that grows all afternoon (issue
    /// #546). UI-owned and session-only, exactly like
    /// [`Self::recording_stop_at`], and ticked once a frame by
    /// [`Self::poll_recording_gate`] — for a tab that is not on screen as well
    /// as the one that is, so a monitor left in the background still splits.
    rec_gate_s: Option<u16>,
    /// Everything the gate carries between frames — the run of silence, a start
    /// still pending, and the holds that stop a manual stop or a refused
    /// start being undone every frame. See [`Self::poll_recording_gate`].
    rec_gate: top_bar::RecGate,
    /// Fade clock for the receive-filter popup behind the BW chip, like
    /// `nr_popup_since`.
    bw_popup_since: Option<f64>,
    /// Fade clocks for the repeater popups in the VFO box — the DUPLEX shift
    /// and the TONE encoder — like `tone_popup_since`.
    duplex_popup_since: Option<f64>,
    rpt_tone_popup_since: Option<f64>,
    /// Whether the band/mode selector is docked beside the panadapter rather
    /// than opened from the top-bar chip, and whether the docked column is
    /// currently shown. Session UI state: hiding the column leaves it docked,
    /// so the band chip brings it straight back. A window too narrow for the
    /// column (see `band_dock_room`) leaves both alone and simply does not draw
    /// it, so widening the window again brings it back.
    band_docked: bool,
    band_dock_visible: bool,
    /// The ZULETZT rows of the band menu, newest first, and the place being
    /// worked now (see `workplaces`).
    workplaces: Vec<sdroxide_types::BandStackEntry>,
    workplace_track: workplaces::WorkplaceTrack,
    /// AUX SP's own view of the spectrum — its zoom, pan and layers — swapped
    /// in for `view` while its window draws, so the two spectra do not mirror
    /// each other (see `undocked::show_detached_module`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    aux_view: ViewState,
    /// The pane the undocked operating panel shows, swapped in for
    /// `view.digi_pane` while its window draws: that window may sit on the
    /// decode list while the main window shows another pane.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    panel_window_pane: usize,
    /// Each tool window's docked/undocked state, by its id — see
    /// `undocked::tool_window`. Session-only.
    tool_windows: std::collections::HashMap<String, undocked::ToolWindowState>,
    /// The operating panel lifted out of its pane as a **floating panel inside
    /// this window** — an `egui::Window` the window manager knows nothing about,
    /// so a tiling compositor cannot lose it. See
    /// `undocked::floating_panel_window`. Session-only.
    panel_floating: bool,
    /// When the operating panel started rising over the panadapter, as a
    /// curtain, on entering a digital mode; `None` once it is up.
    curtain_rise_at: Option<f64>,
    /// The curtain's last partial position (`digi_panel_fraction`), for a
    /// double-click on the handle to go back to from all the way up.
    digi_curtain_prev: f32,
    /// The curtain falling on leaving a digital mode: when it started, from
    /// where, and the mode to switch to once it is down.
    curtain_fall: Option<(f64, f32, Mode)>,
    /// The last mode drawn without a digital panel, to go back to when the lit
    /// digital mode is clicked again. USB until one has been seen.
    last_voice_mode: Mode,
    /// The floating panel rolled up to its title bar.
    panel_rolled: bool,
    /// Whether the **module windows** list is open — the ▣ chip's list, also
    /// on `Ctrl+Alt+W`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    show_windows: bool,
    /// The saved window arrangements (`workspaces.json`), edited on Settings →
    /// UI and recalled with `Ctrl+Alt+1…9, 0`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    workspaces: Vec<sdroxide_types::Workspace>,
    /// The name being typed for the next workspace to save.
    workspace_name: String,
    /// How wide the docked column may be this frame, or `None` where it cannot
    /// dock — see [`top_bar::band_dock_room`]. Settled at the top of the frame
    /// from this app's own column, before the top bar draws the chip that
    /// shows and hides it.
    band_dock_room: Option<f32>,
    /// The height the CW panel needs to show its fixed rows and a receive pane
    /// of its minimum height, measured as it was laid out last frame. The CW
    /// split gives the panel at least this; see `cw_panel`.
    cw_panel_floor: f32,
    /// The height of the CW panel's rows under its receive pane (transmit box,
    /// buttons, message row) as they were laid out last frame.
    cw_rows_below: f32,
    /// The layout in force last frame, so a change can re-apply the style
    /// metrics (chip padding, text sizes) exactly once instead of every frame.
    tier: crate::layout::Tier,
    /// What the compact layout's PTT chip is doing — pressed, latched, or
    /// nothing — so it sends one command per edge rather than one per frame.
    ptt: self::top_bar::PttPress,
    mem_name: String,
    /// Name being typed into the memories window's "new folder" field.
    mem_folder_name: String,
    /// Folder rename in progress: (folder id, text as typed). UI-owned until
    /// the edit commits, exactly like `voice_name_edit`.
    mem_folder_edit: Option<(u32, String)>,
    /// One-shot: focus the rename field on the frame after REN was clicked.
    mem_folder_focus: bool,
    /// The memory being edited in the list, if any — see
    /// [`self::windows::MemoryEdit`].
    mem_edit: Option<self::windows::MemoryEdit>,
    /// One-shot: focus the name field on the frame after EDT was clicked.
    mem_edit_focus: bool,
    /// When CLEAR was clicked once; it asks to be clicked again within
    /// `MEM_CLEAR_ARM_S` (issue #755).
    mem_clear_armed: Option<f64>,
    // Skimmer (CW etc.) spots, newest merge-by-id.
    skimmer_spots: Vec<SkimmerSpot>,
    /// Per-spot last-active timestamp (egui seconds), so a box fades out over
    /// `SKIMMER_FADE_SECS` once its signal stops keying instead of vanishing.
    skimmer_active_at: std::collections::HashMap<u64, f64>,
    // FT8/FT4 digital-mode state.
    digi_decodes: Vec<Decode>,
    /// The receive dial each entry of `digi_decodes` arrived on, index for
    /// index. A decode carries only its audio offset, and the list is kept
    /// across a QSY inside the band, so the dial at export time is not the one
    /// an older decode was heard on.
    digi_decode_dials: Vec<f64>,
    digi_status: Option<DigiStatus>,
    /// PSK/RTTY outgoing text buffer (UI-owned; streamed to the engine, which
    /// reports back how many characters have been sent so we colour them green).
    text_tx: String,
    qso_log: Vec<QsoRecord>,
    /// Cached newest-first ordering and day grouping of [`Self::qso_log`], so
    /// the logbook list does not re-sort and re-group the whole log on every
    /// frame it is open. See `logbook::LogView`.
    log_view: crate::app::logbook::LogView,
    /// The command palette (Ctrl+K). See [`palette`].
    palette: crate::app::palette::Palette,
    /// The station check window is open. See [`checkup`].
    show_check: bool,
    /// The welcome walkthrough. See [`welcome`].
    welcome: crate::app::welcome::Welcome,
    /// QSOs worked since this run started, which is what the FT8 panel's
    /// "Session" readout counts. Deliberately not derived from the logbook: the
    /// log is persisted and grows for ever, so counting it would report every
    /// contact ever made as if it had just been worked.
    session_qsos: usize,
    show_digi_settings: bool,
    /// UI-owned editable copy of the operator config, so typing isn't fought
    /// by the round-tripped status echo. Seeded once from the first status.
    digi_cfg_edit: sdroxide_types::DigiConfig,
    digi_cfg_seeded: bool,
    /// An RSID click made before the digital settings were known: the mode
    /// name, the frequency and when it was clicked. It is finished once
    /// [`Self::digi_cfg_seeded`] is set. See [`Self::rsid_click`].
    rsid_click_pending: Option<(String, f64, std::time::Instant)>,
    /// Whether the CW panel's message-button editor is open (issue #374).
    /// Screen state, not the operator's: the buttons themselves live in
    /// `DigiConfig`.
    cw_macro_edit: bool,
    /// The keyboard-mode message editor (`DigiConfig::text_macros`), the same
    /// window on its own list.
    text_macro_edit: bool,
    /// Whether the CW panel's keyboard-as-straight-key mode is engaged (issue
    /// #322). Screen state: the keyer's engagement lives in the controller,
    /// and this is the toggle's face and where the key is read.
    cw_straight: bool,
    /// Whether the Space bar was down the last frame, so a key press or
    /// release is told to the keyer once — never per frame.
    cw_key_down: bool,
    /// The FT8/FT4 transmit-offset box, as typed. Kept as text rather than a
    /// number so a half-finished figure survives between frames: parsing every
    /// keystroke would rewrite "8" to 200 before the 2 was pressed.
    ///
    /// Refreshed from the engine only while the box is NOT focused, so the
    /// operator's typing is never overwritten by the value they are replacing.
    digi_tx_hz_edit: String,
    /// SSTV image-mode panel state (gallery, TX slots, message, textures).
    sstv: SstvUi,
    /// RF Paint (Spectrum Painting) panel state (text/image + previews).
    rf_paint: RfPaintUi,
    /// Hellschreiber receive raster (scrollback ring + texture).
    hell: crate::hell::HellUi,
    /// FSQ directed-message target callsign ("" = broadcast/ALLCALL).
    fsq_target: String,
    /// JS8: the `To:` callsign the composer addresses. Also what the globe
    /// draws the QSO arc to, JS8 having no QSO sequencer to ask instead.
    js8_target: String,
    /// Callsigns a locator has already been requested for this session,
    /// successful or not. Every lookup is an HTTP round trip on its own thread,
    /// and a busy band puts fifty stations in a heard list.
    ///
    /// Shared by every mode that places stations this way — JS8 and FSQ both
    /// feed the one `callsign_cache`, so asking twice for the same station
    /// would buy nothing.
    grid_looked_up: std::collections::HashSet<String>,
    /// Frame time of the last locator lookup, so they go out one at a time
    /// rather than fifty at once the moment a panel opens.
    grid_lookup_at: f64,
    /// JS8: the last message we transmitted. What `AGN?` — "say again" — is
    /// asking for, and the one reply the operator cannot retype from memory.
    /// Held unaddressed; the composer adds the callsign when it is sent.
    js8_last_sent: String,
    /// FSQ contacts (address book), native-persisted in `contacts.json`.
    fsq_contacts: Vec<sdroxide_types::FsqContact>,
    /// FSQ "add contact" input field.
    fsq_new_contact: String,
    /// Whether the FSQ contacts editor window is open.
    fsq_show_contacts: bool,
    /// FSQ received-image gallery (decoded textures, newest first).
    fsq_rx_images: Vec<egui::TextureHandle>,
    /// Picked-image inbox for FSQ image transmit (raw file bytes).
    fsq_img_inbox: std::sync::Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    /// Mercury / Data2G: who the panel's CONNECT button calls.
    tnc_target: String,
    /// Mercury / Data2G: the line being typed to the connected station.
    tnc_draft: String,
    /// Packet: who the terminal's CONNECT button calls.
    packet_target: String,
    /// Packet: the digipeater path typed beside it.
    packet_via: String,
    /// Packet: what is typed on the terminal's input line but not yet sent.
    packet_draft: String,
    /// Packet: lines already sent, newest last, for the up-arrow.
    ///
    /// A node's command line is retyped constantly — the same `L`, the same
    /// `C CALL`, the same `B` — and at 300 baud retyping is where the typos
    /// come from.
    packet_history: Vec<String>,
    /// Packet: how far back through [`Self::packet_history`] the operator has
    /// walked. `None` means they are typing something new.
    packet_history_at: Option<usize>,
    /// AtCHAT: what is typed on the chat line but not yet sent. The active
    /// chat tab decides where it goes — the common channel, or one callsign.
    atchat_draft: String,
    /// AtCHAT: the open direct-message tabs, in the order they appeared. The
    /// common "CHAT" tab is always present and is not in this list.
    atchat_dm_tabs: Vec<String>,
    /// AtCHAT: the selected chat tab. `None` is the common "CHAT" tab (lines go
    /// to ALL); `Some(call)` is that station's direct-message tab.
    atchat_chat_tab: Option<String>,
    /// AtCHAT: the permanent LOG tab is up — the transcript area shows the
    /// station's on-air activity log instead of a conversation. Takes
    /// precedence over [`Self::atchat_chat_tab`] while set; any other tab
    /// click clears it.
    atchat_show_log: bool,
    /// AtCHAT: newest incoming direct-message timestamp already turned into a
    /// tab, per peer — so closing a tab does not make an old message reopen it.
    atchat_dm_seen: std::collections::HashMap<String, u64>,
    /// AtCHAT: newest incoming direct-message timestamp the operator has viewed
    /// for that peer — drives the unread dot on an inactive DM tab.
    atchat_dm_read: std::collections::HashMap<String, u64>,
    /// AtCHAT: which received image the viewer is showing — an index into the
    /// image-only subset of the status file list, oldest first.
    atchat_img_at: usize,
    /// AtCHAT: received images decoded from disk once and kept as textures,
    /// keyed by file path. `None` marks a path that would not decode, so it is
    /// not retried every frame.
    atchat_img_cache: std::collections::HashMap<String, Option<egui::TextureHandle>>,
    /// APRS: the station icons, decoded once and kept as textures.
    aprs_icons: crate::aprs_icons::AprsIcons,
    /// APRS: the map's centre, zoom and selected station.
    aprs_map: crate::aprs_map::AprsMapState,
    /// ADS-B: the aircraft table and everything the decoder is seeing, as the
    /// engine last sent it. Boxed because it carries every target's position
    /// history and is far larger than anything else held here.
    adsb_status: Option<Box<sdroxide_types::AdsbStatus>>,
    /// ADS-B: the radar picture's pan/zoom and which target is selected.
    adsb_map: crate::adsb_map::AdsbMapState,
    /// Routes by callsign and airport places, fetched as aircraft are heard
    /// (see [`crate::adsb_route`]).
    adsb_routes: crate::adsb_route::RouteBook,
    /// Where this station hears aircraft, by bearing and distance, by the
    /// hour (see [`crate::adsb_coverage`]). Fed as each table arrives.
    adsb_coverage: crate::adsb_coverage::CoverageBook,
    /// How far each setup hears, by day, in SQLite (see
    /// [`crate::adsb_range`]). Fed as each table arrives.
    #[cfg(not(target_arch = "wasm32"))]
    adsb_range: adsb_range_tab::RangeTab,
    /// Every aircraft heard, a line a day, and the types learnt from them
    /// (see [`crate::adsb_log`]). Fed as each table arrives.
    adsb_log: crate::adsb_log::SightingBook,
    /// Where each aircraft went, thinned, a file a day
    /// (see [`crate::adsb_tracks`]). Fed as each table arrives.
    #[cfg(not(target_arch = "wasm32"))]
    adsb_tracks: crate::adsb_tracks::TrackBook,
    /// The DWD precipitation radar for the ADS-B map's WEATHER layer.
    adsb_wx: crate::adsb_wx::WxRadar,
    /// The cloud picture for the ADS-B map's CLOUDS layer.
    adsb_clouds: crate::adsb_clouds::CloudLayer,
    /// The note beside the 1090.000 chip after a gain save or recall, and
    /// when it was set.
    adsb_gain_note: Option<(String, i64)>,
    /// ADS-B: filter for the aircraft list; matches a callsign or an address.
    adsb_filter: String,
    /// ADS-B: the decoder's own settings window is open.
    show_adsb_setup: bool,
    adsb_sort: panels::adsb::AdsbSort,
    adsb_sort_desc: bool,
    adsb_log_sort: panels::adsb::LogSort,
    adsb_log_desc: bool,
    /// The day the sighting log shows; `None` is today, following midnight.
    adsb_log_day: Option<String>,
    /// The log shows the week ending with its day instead of the day.
    adsb_log_week: bool,
    /// The lines the log showed last, for its chart on the right.
    adsb_log_shown: Vec<crate::adsb_log::Sighting>,
    /// The station over time, sampled as the status arrives (chip GRAPHS).
    adsb_graphs: crate::adsb_graphs::Graphs,
    /// The log shows only the aircraft in the live table now (today only).
    adsb_log_live: bool,
    /// AIS: the vessel table and everything the decoder is seeing, as the
    /// engine last sent it. Boxed for the reason the ADS-B one is — a busy
    /// estuary's table, each row carrying a trail, is far larger than anything
    /// else held here.
    ais_status: Option<Box<sdroxide_types::AisStatus>>,
    /// AIS: the chart's pan/zoom and which vessel is selected.
    ais_map: crate::ais_map::AisMapState,
    /// AIS: filter for the vessel list; matches a name, a call sign, a
    /// destination or an MMSI.
    ais_filter: String,
    /// AIS: the decoder's own settings window is open.
    show_ais_setup: bool,
    ais_sort: panels::ais::AisSort,
    ais_sort_desc: bool,
    /// VDL2: everything the decoder has, as the engine last sent it. Boxed
    /// because it carries a whole message log and is far larger than anything
    /// else held here.
    vdl2_status: Option<Box<sdroxide_types::Vdl2Status>>,
    /// VDL2: filter for both panes at once — an address typed in one is the
    /// same question asked of the other.
    vdl2_filter: String,
    /// VDL2: index into the log of the message whose card is open.
    vdl2_selected: Option<usize>,
    /// VDL2: the log frozen where the operator stopped it, and the frame count
    /// at that moment so the panel can say how much has arrived since.
    ///
    /// The *log* rather than the whole status: a busy channel plate is unreadable
    /// — a message an operator is trying to read is pushed up the screen by the
    /// next one before they finish it — but the counters and the channel strip
    /// beside it are what say the receiver is still working, and freezing those
    /// too would look exactly like a decoder that had stopped.
    vdl2_hold: Option<(Vec<sdroxide_types::Vdl2Message>, u64)>,
    /// VDL2: the decoder's own settings window is open.
    show_vdl2_setup: bool,
    vdl2_sort: panels::vdl2::Vdl2Sort,
    vdl2_sort_desc: bool,
    /// APRS: who the message box is addressed to.
    aprs_target: String,
    /// APRS: what is typed in the message box but not yet sent.
    aprs_draft: String,
    /// APRS: which pane of the message column is showing — the conversation or
    /// the raw frames on the channel.
    aprs_show_traffic: bool,
    /// APRS: filter for the station list; matches a callsign or a comment.
    aprs_filter: String,
    /// APRS: what is typed in the latitude and longitude boxes.
    ///
    /// Buffers rather than formatting the config value each frame: half a
    /// typed number does not parse, and a field that reverted to the stored
    /// value on every keystroke could not be typed into at all.
    aprs_lat_buf: String,
    aprs_lon_buf: String,
    /// The last decode the user clicked (not REPLY): its call and map
    /// location, shown as a faint preview marker distinct from the active DX.
    digi_preview: Option<(String, (f64, f64))>,
    /// Height the station card under the FT8/FT4 map took last frame, taken
    /// off the map's height this frame so the two together keep to the map's
    /// budget.
    digi_map_card_h: f32,
    /// Animated centre/zoom of the FT8 world map (eased toward the fit target).
    map_view: crate::widgets::worldmap::MapView,
    /// Which decoded stations are currently up, and how brightly. Shared with
    /// the 3D globe so the flat map and the globe never disagree.
    digi_stations: crate::digi_map::DigiStations,
    /// The stations the decode list is showing right now, after its CQ-only
    /// and new-only filters, each with the locator it is known by: what the
    /// FT8 panel map pins. Written by the list, read by the map beside it.
    digi_list_pins: Vec<crate::digi_map::ListPin>,
    /// Call → locator from the logbook, keyed by log length like the other
    /// log caches: where a station in the list sent no grid this session.
    log_grid_cache: Option<(usize, std::collections::HashMap<String, String>)>,
    /// Every source's view of what is getting through, per band. Fed by the
    /// decode list, the WSPR receptions, the logbook and — when it is switched
    /// on — the Reverse Beacon Network; drawn by the flat map and the globe
    /// from this one copy so the two cannot disagree.
    prop: crate::prop_map::PropStore,
    /// N0NBH's published band conditions: a forecast, not a measurement.
    ///
    /// Fetched hourly in the background from the first frame, because the band
    /// menu shows them and the band menu is always there. `None` only until the
    /// first fetch lands, or when there is no cached copy and no network.
    band_conditions: Option<sdroxide_solar::BandConditions>,
    /// The in-flight fetch, if there is one.
    band_conditions_fetch:
        Option<std::sync::mpsc::Receiver<Option<sdroxide_solar::BandConditions>>>,
    /// Frame clock reading after which another fetch is due. The worker decides
    /// whether that turns into a request or a cache read; this only decides
    /// when to ask it.
    band_conditions_due: f64,
    /// Whether the Sun is up at the operator's own locator, recomputed a few
    /// times a minute. Which half of the published table to read.
    daylight: bool,
    /// When `daylight` was last worked out, so the ephemeris is not run on
    /// every frame for an answer that changes twice a day.
    daylight_at: f64,
    /// The BANDS window.
    show_bands: bool,
    /// The PLAYBACK window's state — see [`playback::PlaybackUi`].
    pub(in crate::app) playback: playback::PlaybackUi,
    /// The WEATHER SATELLITES window and the picture it shows — see
    /// [`wxsat::WxsatUi`].
    wxsat: wxsat::WxsatUi,
    /// The RADIOSONDES window, its map and the SondeHub layer — see
    /// [`sonde::SondeUi`].
    sonde: sonde::SondeUi,
    /// The TRANSMIT window — what the compact strip's TX chip opens. A window
    /// rather than a drop-down so it can be dragged off whatever it would
    /// otherwise cover (the S-meter, on most layouts) and left open through an
    /// over (issue #525).
    show_tx_window: bool,
    /// The propagation field rendered to pixels, rebuilt only when it moves.
    prop_heat: crate::prop_map::PropHeat,
    /// The grey-line (night/twilight) overlay rendered to pixels, rebuilt at
    /// most once a minute.
    night_shade: crate::prop_map::NightShade,
    /// WSPR receptions, newest first: what this station decoded, and — when the
    /// WSPRnet download is on — who decoded this station. Capped at
    /// [`crate::app::panels::wspr::WSPR_SPOT_ROWS`]; the propagation store keeps
    /// the long view, this is only what the panel lists.
    wspr_spots: Vec<sdroxide_types::WsprSpot>,
    /// PI4 receptions, newest first — what this station decoded. Capped at
    /// [`crate::app::panels::pi4::PI4_SPOT_ROWS`]. No propagation-store
    /// counterpart, unlike `wspr_spots`: a PI4 message carries no grid
    /// square, so there is no path to fold into the map.
    pi4_spots: Vec<sdroxide_types::Pi4Spot>,
    /// Location of the decode row hovered this frame, shown on the map as a
    /// bright yellow dot. Frame-scoped (set by the decode list, read by the map).
    digi_hover_ll: Option<(f64, f64)>,
    /// The FT8 free-text entry, sent verbatim in the next transmit slot.
    digi_free_text: String,
    /// Country-flag textures, uploaded on first use and kept for the session.
    /// Lives on the app rather than in the decode list because the list is
    /// rebuilt from scratch every frame, and the JS8 heard list draws the same
    /// flags from the same entities.
    flags: crate::flags::Flags,
    /// Logbook overlay open state, and the in-progress new/edit entry (if any).
    show_logbook: bool,
    /// The Morse trainer window and its persisted progress.
    morse: morse::MorseState,
    /// The Winlink mail window. Holds its own view state; the mailbox itself
    /// lives engine-side and is read a page at a time.
    pub(in crate::app) mail: winlink::MailUi,
    log_edit: Option<LogEditForm>,
    // ── Network cockpit (spots / lookup / uploads) ──
    /// Latest merged network spots (DX cluster / POTA / SOTA / PSK Reporter).
    spots: Vec<Spot>,
    /// Latest feed/connection status line (cluster state, feed errors).
    net_status: Option<String>,
    /// Bumped whenever `spots` or `net_status` changes, so the multi-radio
    /// shell can hand the station radio's feeds to the other tabs without
    /// comparing or cloning the list every frame.
    spots_gen: u64,
    /// The station radio's `spots_gen` this tab last took its spots from, in a
    /// multi-radio window — see [`SdroxideApp::adopt_spot_feed`].
    adopted_spots_gen: Option<u64>,
    /// Spots window open state.
    show_spots: bool,
    /// Show only spots that fall inside the current panadapter view span.
    spot_in_view_only: bool,
    /// The SPOTS window's map: its view, and the spot it marks — picked in
    /// the list or by its label on the waterfall.
    spots_map_view: crate::widgets::worldmap::MapView,
    spots_map_pick: Vec<Spot>,
    /// The SPOTS map's placed spots, kept while the shown list is unchanged.
    spots_map_cache: spots::SpotsMapCache,
    /// The next LIST frame scrolls the first pick into view: set by a pick
    /// on the map or the waterfall, cleared once the list has shown it.
    spots_list_focus: bool,
    /// Fuzzy search query for the spot list. Narrows the list in the SPOTS
    /// window only — the waterfall labels are positioned by frequency, so
    /// reordering them by match quality would mean nothing.
    spot_search: String,
    /// The broadcast schedule in use: the cached season file plus the operator's
    /// own entries, or the compiled-in copy until a download lands.
    broadcast: Vec<sdroxide_types::BroadcastStation>,
    /// The subset of `broadcast` on air right now, as spots. Rebuilt when the
    /// UTC minute rolls over — the finest granularity a schedule changes at —
    /// rather than every frame.
    broadcast_spots: Vec<Spot>,
    /// The labels TCI clients placed on this radio with `SPOT:`, from its own
    /// engine — never borrowed from the station radio as `spots` are, because
    /// they mark this radio's panorama.
    tci_spots: Vec<Spot>,
    /// The UTC minute `broadcast_spots` was built for.
    broadcast_minute: i64,
    /// An in-flight schedule download, if one is running.
    broadcast_fetch: Option<std::sync::mpsc::Receiver<persist::ScheduleFetch>>,
    /// What the last download did, for the settings panel. `None` while one is
    /// running or before any has been attempted.
    broadcast_fetch_status: Option<Result<String, String>>,
    /// The UTC day the season was last checked on. A season change is a calendar
    /// event, so checking once a day catches it without a timer.
    broadcast_checked_day: i64,
    /// UI-owned editable copy of the network config (edited in the Settings
    /// dialog's Spots / FreeDV / Uploads tabs). Carries no operator identity —
    /// that comes from the digi config, edited on the General tab.
    ///
    /// Seeded from `RadioEvent::StationConfig` — the engine's copy, wherever
    /// the engine is running — and left alone afterwards so typing sticks. The
    /// tabs that edit it stay disabled until it has arrived: applying an
    /// unseeded copy would write defaults over the station's real config.
    net_cfg_edit: NetworkConfig,
    net_cfg_seeded: bool,
    // ── Built-in TCI server ──
    /// UI-owned editable copy of the TCI server config, seeded from the engine
    /// like the network config above.
    tci_srv_edit: sdroxide_types::TciServerConfig,
    tci_srv_seeded: bool,
    /// The TCI server config this radio's engine last announced — adopted on
    /// every `RadioEvent::StationConfig`, unlike the edit copy above, because
    /// it is what the roster reports for this radio to the other tabs (their
    /// Servers page names the ports already taken) and what Settings → Radio
    /// shows. `None` until the engine has spoken.
    tci_srv_cfg: Option<sdroxide_types::TciServerConfig>,
    /// Live server status (bound address, connected clients, bind error) from
    /// `RadioEvent::TciServerStatus`.
    tci_srv_status: Option<TciServerStatus>,
    // ── Built-in rigctld server ──
    /// UI-owned editable copy of the rigctld config, seeded from the engine.
    rigctld_edit: sdroxide_types::RigctldConfig,
    rigctld_seeded: bool,
    // ── WSJT-X UDP broadcast (decodes / status / QSOs for the loggers) ──
    /// UI-owned editable copy, seeded from the engine like the configs above.
    wsjtx_edit: sdroxide_types::WsjtxConfig,
    wsjtx_seeded: bool,
    // ── Received pictures → FTP ──
    /// UI-owned editable copy, seeded from the engine like the configs above.
    picup_edit: sdroxide_types::PictureUploadConfig,
    picup_seeded: bool,
    /// Where received pictures are saved: the dialog's copy, seeded like the
    /// configs above.
    folders_edit: sdroxide_types::PictureFolders,
    folders_seeded: bool,
    /// When a TEST went out, while its answer is awaited. Cleared by the
    /// answer, or after a while if none comes (the station may have gone).
    picup_test_pending: Option<f64>,
    /// The last TEST's answer, with the certificate the server presented.
    picup_test: Option<sdroxide_types::PictureUploadStatus>,
    /// How the most recent picture upload went.
    picup_last: Option<sdroxide_types::PictureUploadStatus>,
    /// Live status from `RadioEvent::RigctldStatus`. Same shape as the TCI
    /// server's, so the two share one status type.
    rigctld_status: Option<TciServerStatus>,
    /// Mode-S Beast in and out, as the station has it, and the edit the
    /// settings dialog and the ADS-B panel work on. Seeded from the station
    /// config, like `rigctld_edit`.
    beast_edit: sdroxide_types::BeastConfig,
    beast_seeded: bool,
    /// Live status of the Beast output, from `RadioEvent::BeastStatus`.
    beast_status: Option<TciServerStatus>,
    /// Editable "extra cluster commands" (one per line), split into
    /// `net_cfg_edit.cluster.commands` on apply.
    net_cluster_cmds: String,
    /// The same for the RBN reader's post-login commands, which is where an
    /// operator narrows the skimmer firehose to their own continent.
    net_rbn_cmds: String,
    /// Rolling upload/lookup result log for the spots window (newest first).
    net_log: Vec<String>,
    /// Latest credential-check result per logging service, and which checks are
    /// still in flight. Not persisted: an answer from an hour ago says nothing
    /// about the password typed since, and a stale green tick is worse than no
    /// tick at all.
    login_tests:
        std::collections::HashMap<sdroxide_types::LoginTarget, sdroxide_types::LoginTestResult>,
    login_tests_pending: std::collections::HashSet<sdroxide_types::LoginTarget>,
    /// What the last Wavelog connection check found — the station locations
    /// the settings offer, and a certificate waiting to be trusted. Not
    /// persisted, for the reason `login_tests` is not.
    wavelog_probe: Option<sdroxide_types::WavelogProbe>,
    /// When (egui time) the Wavelog retry queue is next looked at. See
    /// `SdroxideApp::wavelog_retry_tick`.
    wavelog_retry_at: f64,
    /// QSOs Wavelog refused outright this session — a callsign that is not
    /// the location's, say. Left out of the automatic retry, which would only
    /// be refused again every few minutes until the settings change; the
    /// "send unsent" button still includes them, and a restart forgets.
    wavelog_refused: std::collections::HashSet<u64>,
    /// How far each Wavelog station location has been downloaded into the
    /// logbook — see [`sdroxide_types::WavelogSyncState`].
    wavelog_sync: sdroxide_types::WavelogSyncState,
    /// When (egui time) the next Wavelog download is due. 0 until the first
    /// look, which schedules one shortly after start.
    wavelog_sync_at: f64,
    /// When the running download was asked for (egui time); `None` when none
    /// is. Lets a download whose end never arrived — an engine restarted
    /// under it — stop blocking the next one.
    wavelog_sync_running: Option<f64>,
    /// What the running download has done so far, for the line it ends with.
    wavelog_sync_tally: sdroxide_types::WavelogMerge,
    /// The last download's outcome, for the settings tab.
    wavelog_sync_status: Option<String>,
    /// A download the settings tab asked for (`Some(full)`), picked up by the
    /// frame's tick. A cell because the settings are drawn through `&self`.
    wavelog_sync_request: std::cell::Cell<Option<bool>>,
    /// A full resync's download as it arrives: the contacts, and the highest
    /// record id seen per location.
    wavelog_resync_rx: Option<(Vec<QsoRecord>, std::collections::BTreeMap<u32, u64>)>,
    /// A full resync worked out and waiting for the operator to approve or
    /// discard it in the settings tab, with the cursors it leaves behind.
    wavelog_resync: Option<(sdroxide_types::WavelogResync, std::collections::BTreeMap<u32, u64>)>,
    /// The operator's answer to `wavelog_resync` — apply (`true`) or discard —
    /// carried out by the frame's tick, for the reason the request is a cell.
    wavelog_resync_answer: std::cell::Cell<Option<bool>>,
    /// Inbox for an ADIF file chosen via the native "Import" dialog (a picker
    /// thread writes; the UI drains it each frame).
    adif_import_inbox: crate::download::LoadInbox,
    /// Inbox for a CHIRP CSV channel list chosen via the memories window's
    /// "Import" button — its own, beside the ADIF one, so a log import and a
    /// channel import cannot land in each other's parser.
    chirp_import_inbox: crate::download::LoadInbox,
    /// Inbox for a settings bundle chosen on the General tab (issue #356).
    /// Native only — the browser has no filesystem to pick one from, and the
    /// settings it would replace are on the engine's machine anyway.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    settings_import_inbox: crate::download::LoadInbox,
    /// What the last settings export or import did, shown beside the buttons
    /// until the dialog is closed. Not persisted: it describes an action, not a
    /// setting, and one from a previous session would be a lie about this one.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    settings_transfer_note: Option<String>,
    /// Callsigns queued for lookup, drained into commands each frame.
    pending_lookups: Vec<String>,
    /// Everything callsign lookup has resolved this session, by callsign. Kept
    /// because a JS8 station's locator usually never arrives on the air —
    /// only heartbeats and CQs carry one — so the map has nothing else to
    /// place the rest of the conversation by.
    callsign_cache: std::collections::HashMap<String, CallsignInfo>,
    /// QSO uploads queued (id, single-record ADIF, targets), drained to commands.
    pending_uploads: Vec<(u64, String, Vec<UploadTarget>)>,
    /// Awards dashboard open state + band filter ("" = all bands).
    show_awards: bool,
    /// Grid tracker window open state, and its pan/zoom + heard-layer toggle.
    show_grid: bool,
    grid_tracker: crate::app::grid_tracker::GridTracker,
    awards_band: String,
    /// Cached award tally, keyed by (log length, band filter).
    awards_cache: Option<(usize, String, sdroxide_types::Awards)>,
    /// The same tally placed on the globe for the 3D view's award layer, keyed
    /// the same way. Shared rather than copied: it is three hundred entities
    /// and the window republishes it every frame.
    awards_heat: Option<(usize, String, Arc<Vec<sdroxide_types::EntitySlot>>)>,
    /// Cached set of worked DXCC entity names, keyed by log length (for the
    /// "new entity" spot badge).
    worked_entities_cache: Option<(usize, std::collections::HashSet<String>)>,
    /// Cached membership sets over the log, keyed by log length — the decode
    /// list asks these which stations would be a new one, every row, every slot.
    log_index_cache: Option<(usize, sdroxide_types::LogIndex)>,
    /// F1 help: the embedded user manual with a navigation outline.
    help: crate::help::Help,
    /// Control inputs: keyboard/mouse bindings, MIDI, and what is held right now.
    input: crate::input::InputRuntime,
    /// MIDI ports as `(id, name)`, enumerated when the settings dialog opens
    /// (touching the host MIDI stack is too slow for per-frame).
    midi_in_ports: Vec<(String, String)>,
    midi_out_ports: Vec<(String, String)>,
    /// Solar-system 3D view, shown in its own OS window (native-only).
    #[cfg(not(target_arch = "wasm32"))]
    solar: crate::solar3d::Solar3d,
    /// The operator's satellite additions: element sets they pasted in or
    /// subscribed to, and their frequency corrections. Shared by `Arc` because
    /// the solar window's render closure takes a handle it outlives any borrow
    /// of; replaced wholesale on every edit rather than mutated in place.
    ///
    /// Seeded from the engine like the network config: the subscribed listings
    /// are fetched — and cached — on the machine the engine runs on, which is
    /// the only one a browser client can reach.
    sat_cfg: std::sync::Arc<sdroxide_types::SatConfig>,
    /// The settings dialog's working copy, its transient state, and what each
    /// subscription's last fetch did.
    sat_cfg_edit: sdroxide_types::SatConfig,
    sat_cfg_seeded: bool,
    sat_ui: SatEditState,
    sat_sub_status: Vec<sdroxide_types::TleSubStatus>,
    /// The engine's satellite lock, mirrored from [`RadioEvent::SatTrack`].
    /// `Some` while a lock is active — the SAT window's live pane, the top-bar
    /// accent and the 3D view's highlight all read this one field.
    sat_track: Option<sdroxide_types::SatTrackStatus>,
    /// The SAT window and everything it remembers between frames.
    show_sat: bool,
    sat_win: sat::SatWinState,
    /// Which page of the SAT window is showing. QO-100 is one of them — it is
    /// a satellite, and it has no window of its own.
    sat_tab: sat::SatTab,
    /// What the QO-100 page remembers between frames.
    qo100_win: qo100::Qo100WinState,
    /// The rotctld client's health, mirrored from
    /// [`RadioEvent::RotatorStatus`].
    rotator_status: Option<(bool, f64, f64, Option<String>)>,
    /// The rotator settings dialog's working copy, seeded once like the
    /// server configs.
    rot_cfg_edit: sdroxide_types::RotatorConfig,
    rot_cfg_seeded: bool,
    /// The external T/R switch's health, mirrored from
    /// [`RadioEvent::RelayStatus`]. Replayed on connect by the server, so a
    /// remote client is told about a relay that is not answering before it
    /// touches PTT rather than after.
    relay_status: sdroxide_types::RelayStatus,
    /// The T/R switch settings dialog's working copy, seeded once like the
    /// server configs.
    relay_edit: sdroxide_types::RelayConfig,
    relay_seeded: bool,
    /// The switching devices the engine's machine can see, from
    /// [`sdroxide_types::DeviceProbe::Relays`].
    relay_devices: Vec<sdroxide_types::RelayDevice>,
    /// The Hardrock amplifier, mirrored from [`RadioEvent::AmpStatus`] and
    /// replayed on connect like the T/R switch's.
    amp_status: sdroxide_types::AmpStatus,
    /// The Amplifier settings tab's working copy, seeded once like the relay's.
    amp_edit: sdroxide_types::AmpConfig,
    amp_seeded: bool,
    /// The AMP window, and which reading its meter shows.
    show_amp: bool,
    /// The AMP window's last state has been read back from the settings.
    amp_restored: bool,
    /// When the AMP window's place or picks last changed and are still to be
    /// written to the settings file.
    amp_save_at: Option<f64>,
    amp_meter: amp::AmpMeters,
    /// The station's IARU region, as the General tab's dropdown last showed it.
    ///
    /// Unlike the config buffers around it this is not seeded-once-then-owned
    /// by the dialog: it is overwritten by every `StationConfig` announcement,
    /// because the band plan the whole client draws with has to be the
    /// station's and not a stale local guess. The dropdown writes through it to
    /// [`Command::SetRegion`].
    region_edit: sdroxide_types::Region,
    /// Weather fax: the chart being painted and the gallery of saved ones.
    wefax: crate::wefax::WefaxUi,
    /// Whether the operator has dismissed the out-of-band transmit warning
    /// this session. Never persisted: `--oob-tx` has to be passed again on the
    /// next launch, so the warning has to be acknowledged again too.
    oob_tx_ack: bool,
    /// The sign-in screen a server that asks for a password puts up, in place
    /// of everything above.
    login: crate::login::LoginForm,
    /// Who may connect to *this* machine's server, edited on the General tab.
    ///
    /// Only shown — and only meaningful — when the engine is in this process:
    /// these are `config.toml` on the machine the radio is attached to, so a
    /// remote client has nothing here to read them from and no business
    /// writing them. Left at the default and never persisted in the browser.
    remote_access: sdroxide_types::RemoteAccess,
    /// Which station the **Remote** tab dials — the address as last entered,
    /// read from this machine's `config.toml` and written back as it is typed.
    /// Belongs to the screen, not to the station, so unlike `remote_access` it
    /// is editable from every native client.
    #[cfg(not(target_arch = "wasm32"))]
    remote_server: sdroxide_types::RemoteServer,
    /// What the last CONNECT from the Remote tab did — "connecting…" while the
    /// shell has it, then whatever came back. Shown on that tab, because a
    /// connection that failed to open leaves no tab of its own to say so.
    #[cfg(not(target_arch = "wasm32"))]
    remote_status: Option<Result<String, String>>,
    // ── Multi-radio (see `crate::multi::MultiApp`) ──
    /// Whether this instance is the focused tab. Always true in a single-radio
    /// session. Gates the announcer and the window title: a background radio
    /// keeps decoding, but it stays quiet and leaves the title alone.
    focused: bool,
    /// Whether this instance writes the station-wide storage keys (UI
    /// settings, logbook backup, input bindings) in `save`. Exactly one tab
    /// does, or the last tab to save would overwrite the others'.
    station_writer: bool,
    /// This instance's per-radio storage key for the view state: `"view"` for
    /// radio 0 — so a single-radio install keeps its saved layout — and
    /// `"view:<id>"` for every other radio.
    view_key: String,
    /// Multi-radio: another tab may append to the logbook file between this
    /// copy's reads, so re-read it before appending. False when this is the
    /// only instance, where the copy in memory is always current.
    shared_log: bool,
    /// This radio's id — keys this tab's GPU waterfall history apart from the
    /// other tabs'.
    radio_id: u32,
    /// The station's radio roster as the shell last published it, drawn at the
    /// top of Settings → Radio. Empty outside a multi-radio session (remote
    /// clients, the browser), which is also what hides the area there.
    radio_roster: Vec<RadioChip>,
    /// Whether the shell can build a radio of this machine's own — false in a
    /// client that only ever drives somebody else's station (`--connect`),
    /// where the roster's "+" would open nothing. Connecting to a *further*
    /// server is a different matter and stays available there.
    can_add_radio: bool,
    /// Radio-management actions the settings dialog asked for this frame. The
    /// dialog lives inside one tab and cannot reach the shell that owns the
    /// tab set, so requests are returned as values and drained by
    /// [`crate::multi::MultiApp`] after the frame — the same arrangement the
    /// solar window's LOCK button uses.
    radio_tab_requests: Vec<RadioTabRequest>,
    /// Whether another radio is open to paste onto; set by the shell each
    /// frame, so the 📋 chip only shows where it can do something.
    clip_peers: bool,
    /// What the shell's clipboard holds, if anything (chip lit on every
    /// radio while it does; the tooltip names it).
    clip: Option<Clip>,
    /// The radio rename in progress on the settings page: (radio id, text as
    /// typed). UI-owned until the edit commits — the roster republishes every
    /// frame, and a field bound straight to it would fight the keyboard —
    /// exactly like `voice_name_edit` and `mem_folder_edit`.
    radio_name_edit: Option<(u32, String)>,
}

/// One radio in the roster the shell publishes to the focused tab — what a
/// tab chip shows, wherever it is drawn.
#[derive(Clone)]
pub(crate) struct RadioChip {
    /// The *tab's* id, which is what a [`RadioTabRequest`] names. Not what the
    /// station this radio belongs to calls it — see [`Self::station_id`].
    pub id: u32,
    /// Which station this radio is on: empty for this machine's own, and the
    /// address for one reached over the network
    /// ([`SdroxideApp::station_key`]).
    pub station: String,
    /// The id that station knows this radio by
    /// ([`SdroxideApp::station_radio_id`]). What goes into a configuration
    /// stored on that station — a panadapter pairing names the receiver this
    /// way, because the file it is written to lives there.
    pub station_id: u32,
    /// The operator's own name, exactly as typed — empty until they rename
    /// the radio. What the rename field edits.
    pub name: String,
    /// The name this radio carries while `name` is empty: its interface type
    /// ("TCI", "RTL-SDR", …), or a neutral "Radio N" while it has none. What
    /// the chips display by default, and the rename field's hint.
    pub default_name: String,
    pub tx_on: bool,
    pub error: bool,
    pub muted: bool,
    pub focused: bool,
    /// The radio that has borrowed this one as its panadapter receiver, when
    /// one has, by *tab* id — this is for naming it on screen and for asking
    /// the shell to reopen it, both of which are tab-side. Such a radio is off
    /// the main window's strip (its front end belongs to the borrower) but
    /// stays in this roster, because this is where its interface is configured
    /// and where the pairing is undone.
    pub attached_to: Option<u32>,
    /// Whether this radio is switched on. Off means its interface is not open
    /// — no device claimed, no rig dialled — while its tab, its engine and its
    /// whole configuration stay exactly where they are.
    pub enabled: bool,
    /// Whether *this* station is where that switch lives. False for a radio at
    /// the far end of a connection: it is switched on and off where it is, and
    /// this machine's roster has no entry for it to record.
    pub switchable: bool,
    /// Whether the roster this radio is in can be edited from here — radios
    /// added beside it, and this one closed. True for one of this machine's own
    /// (the roster is a file here) and for one on a station that takes roster
    /// edits from a client; false for a browser tab's own machine, which has no
    /// roster, and for a station whose host did not wire that up.
    pub roster_editable: bool,
    /// Whether this is the first radio of the station that holds it — the one
    /// that runs the station-wide network services and answers at its plain
    /// `/ws`. It is not offered for closing anywhere, because no station will
    /// let go of it.
    pub first_of_station: bool,
    /// This radio's built-in TCI server as its engine announced it — `None`
    /// until it has. Each radio binds its own server, so a port is only taken
    /// for the radio being edited if another radio of the same station holds
    /// it; Settings → Servers reads that off here.
    pub tci: Option<TciBrief>,
    /// This radio's rigctld server, the same way: each radio binds its own
    /// from its own `rigctld.json` (#1056).
    pub rigctld: Option<TciBrief>,
}

/// One radio's TCI or rigctld server in a word: whether it is on, on which
/// port, and whether the engine failed to bind it (the port held by another
/// program).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TciBrief {
    pub enabled: bool,
    pub port: u16,
    pub failed: bool,
}

impl RadioChip {
    /// What a tab chip shows: the operator's name, else the derived default.
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() { &self.default_name } else { &self.name }
    }
}

/// What to call radio `id` given the roster, falling back to its number for a
/// radio that is not in it (a roster still filling in, a hand-edited file).
pub(crate) fn radio_name(roster: &[RadioChip], id: u32) -> String {
    roster
        .iter()
        .find(|c| c.id == id)
        .map_or_else(|| tr!("app-radio", id = id + 1), |c| c.display_name().to_string())
}

/// A radio-management action requested from inside a tab (the settings
/// dialog's copy of the strip), acted on by the shell.
pub(crate) enum RadioTabRequest {
    /// Switch to this radio, carrying the settings dialog along: the origin's
    /// closes, the target's opens on its Radio page.
    Focus(u32),
    /// [`RadioTabRequest::Focus`], opening on the Servers page instead: the
    /// radio picker there switches which radio's TCI server is edited, and
    /// that server is the target tab's, reached through its own engine.
    FocusServers(u32),
    /// Put another radio in a roster. `station` is empty for this machine's own
    /// — the "+" the shell has always had — and otherwise the station key of a
    /// connection ([`SdroxideApp::station_key`]), which asks the station at the
    /// far end to add one to *its* roster.
    ///
    /// The distinction is the whole point on a native client: a screen holding
    /// its own dongle and a remote station has two rosters in one tab strip,
    /// and "add a radio" means nothing until it says which. A browser has only
    /// the station's.
    ///
    /// `preset` is what "Public SDRs" uses: the new radio comes up already
    /// pointed at the receiver that was picked, rather than arriving blank with
    /// its settings page open for an address to be typed into. `None` is the
    /// plain "+" chip, which does exactly that.
    ///
    /// `name` is the name the new radio is given; `None` leaves it to be named
    /// after its interface, as before. "Public SDRs" gives the receiver's
    /// directory name (HDZ 2026-11-04). Only for a radio on this machine: a
    /// radio added at a station is named there.
    Add {
        station: String,
        preset: Option<Box<sdroxide_types::RadioConfig>>,
        name: Option<String>,
    },
    /// Open somebody else's station as a tab of its own: dial this WebSocket
    /// URL and, if it answers, show it under `name`. Queued by the **Remote**
    /// tab's CONNECT button — the connection is made by the shell, because
    /// only it can add a tab to hold it.
    ///
    /// Native only, like the Remote tab that queues it: the address it dials
    /// is remembered in this machine's `config.toml`, which a browser has no
    /// equivalent of. A browser client reaches the radios of the station that
    /// served it, which arrive by themselves.
    #[cfg(not(target_arch = "wasm32"))]
    Connect {
        url: String,
        name: String,
    },
    Close(u32),
    Mute {
        id: u32,
        muted: bool,
    },
    /// Record the operator's name for this radio; empty goes back to the
    /// interface-derived default.
    Rename {
        id: u32,
        name: String,
    },
    /// Switch this radio on or off — open its interface, or let it go while
    /// keeping everything it is configured as.
    Power {
        id: u32,
        on: bool,
    },
    /// Rebuild another radio's front end. Queued when a radio that has been
    /// lent out as a panadapter receiver is reconfigured: the device is open on
    /// the *borrower's* engine, so Apply on the lender's own page has to reach
    /// the borrower or nothing it changed takes effect.
    Reopen(u32),
    /// Take this tab's radio out of the roster of the station it belongs to —
    /// a station somewhere else, reached over the network. Its configuration
    /// stays there, exactly as a local radio's does when it is closed here.
    ///
    /// Deliberately not what [`RadioTabRequest::Close`] does to such a tab:
    /// closing a connection is hanging up, and hanging up must not be able to
    /// delete somebody's radio. The tab named here is a *tab* id; the shell
    /// translates it into the id its station knows it by.
    RemoveFromStation(u32),
    /// Show the radios in this left-to-right order (issue #224): the whole
    /// strip, by tab id, as the operator dragged it.
    ///
    /// The whole order rather than "move this one there" so that applying it is
    /// idempotent and cannot half-happen: the shell sorts its tabs to match and
    /// ignores an id it does not have. Only this machine's own radios are
    /// recorded — a connection is not in any roster here — so a reordered
    /// connection stays where it was put for the session and comes back at the
    /// end of the strip next time.
    Reorder(Vec<u32>),
    /// The clipboard (📋): copy this radio's frequency, mode and filter into
    /// the shell's clipboard, paste the clipboard onto this radio, or empty
    /// it. The shell holds the clipboard; it stays filled while the operator
    /// moves between radios, so one copy can be pasted onto several.
    Clip(ClipAct),
}

/// What a click on the clipboard chip asks the shell to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ClipAct {
    /// Fill the clipboard from this radio.
    Copy(Clip),
    /// Lay the clipboard on this radio; the clipboard stays filled.
    Paste,
    /// Empty the clipboard.
    Clear,
}

/// What the clipboard carries from one radio to another: the dial, the mode
/// and the passband.
// Why: HDZ 2026-11-12: "eine Funktion für die Übertragung von Frequenzen
//      zusammen mit dem Betriebsmode … kopieren nur im Programm selber, meist
//      von einem Empfänger zum anderen"; "wenn ich zum ersten Mal klicke,
//      sollte ein kleines Clipboard gefüllt werden, was, wenn ich das Radio
//      wechsle, gefüllt bleibt".
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Clip {
    pub hz: f64,
    pub mode: sdroxide_types::Mode,
    pub lo: f32,
    pub hi: f32,
}

/// The pure half of [`SdroxideApp::tx_chrome_ok`], so the rule can be tested
/// without a radio, a mode or a window.
pub(in crate::app) fn tx_chrome_ok(tx_capable: bool, mode: sdroxide_types::Mode) -> bool {
    tx_capable && !mode.is_rx_only()
}

impl SdroxideApp {
    fn set_map_relief(&mut self, relief: bool) {
        self.ui_settings.map_relief = relief;
        self.applied_map_relief = relief;
        crate::theme::set_map_relief(relief);
    }

    pub fn new(cc: &eframe::CreationContext<'_>, ctrl: Box<dyn RadioController>) -> Self {
        Self::new_tab(&cc.egui_ctx, cc.storage, cc.wgpu_render_state.clone(), ctrl, 0, true)
    }

    /// One radio tab of a multi-radio session ([`crate::multi::MultiApp`]).
    /// Takes the creation context's pieces rather than the context itself,
    /// because a tab added from the "+" chip is built long after startup, when
    /// no [`eframe::CreationContext`] exists any more.
    pub fn new_tab(
        egui_ctx: &egui::Context,
        storage: Option<&dyn eframe::Storage>,
        wgpu_render_state: Option<eframe::egui_wgpu::RenderState>,
        ctrl: Box<dyn RadioController>,
        radio_id: u32,
        station_writer: bool,
    ) -> Self {
        // The look and the font sizes must be selected before `theme::apply`
        // reads them, or the first frame flashes the default theme at the
        // default scale.
        let ui_settings = load_ui_settings(storage);
        let band_dock = persist::load_band_dock();
        crate::theme::set_look(
            ui_settings.theme,
            ui_settings.button_style,
            ui_settings.window_style,
        );
        crate::theme::set_font_sizes(
            ui_settings.skimmer_font_size,
            ui_settings.waterfall_font_size,
            ui_settings.menu_font_size,
        );
        crate::theme::set_spot_colors(&ui_settings.spot_colors);
        crate::theme::set_bandplan_colors(&ui_settings.bandplan_colors);
        crate::theme::set_map_cities(ui_settings.map_cities);
        crate::theme::set_map_relief(ui_settings.map_relief);
        crate::theme::set_waterfall_smooth(ui_settings.waterfall_smooth);
        crate::theme::set_ui_zoom(ui_settings.ui_zoom);
        crate::i18n::set_language(ui_settings.language);
        crate::theme::apply(egui_ctx);
        // What this renderer will carry. Gathered here because it is the one
        // place that holds the render state and the controller at once, and
        // because none of it changes for the life of the window.
        let display_class = wgpu_render_state.as_ref().map(|rs| {
            let info = rs.adapter.get_info();
            waterfall_gpu::DisplayClass {
                max_texture_dim: rs.device.limits().max_texture_dimension_2d,
                device_type: info.device_type,
                backend: info.backend,
                remote: ctrl.engine_is_remote(),
                cores: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            }
        });
        if let Some(rs) = &wgpu_render_state {
            waterfall_gpu::init(rs);
        }
        // The world under the flat maps, decoded off the UI thread while the
        // window is still coming up (see `crate::basemap`).
        crate::basemap::prime();
        // Radio 0 keeps the historical key, so an existing installation keeps
        // its saved layout.
        let view_key = if radio_id == 0 { "view".to_string() } else { format!("view:{radio_id}") };
        let mut view: ViewState =
            storage.and_then(|s| eframe::get_value(s, &view_key)).unwrap_or_default();
        view.migrate();
        // Copied out before `view` is moved into the struct below.
        #[cfg(not(target_arch = "wasm32"))]
        let solar3d_view = view.solar3d;
        #[cfg(target_arch = "wasm32")]
        let _ = &wgpu_render_state;
        SdroxideApp {
            ctrl,
            display_class,
            wf_row_scale: 1.0,
            panadapter_px: 0,
            caps: None,
            state: RadioState::default(),
            frame: None,
            snr_grid: None,
            snr_last: None,
            snr_labels: Default::default(),
            catalog_schedule: None,
            catalog_aoki: None,
            catalog_imports: 0,
            wide_frame: None,
            wide_grid: None,
            wide_guide: None,
            wide_wf: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            rec_tab: Default::default(),
            meters: None,
            last_swr: None,
            xvtr_prev_ant: None,
            memories: Vec::new(),
            mem_folders: Vec::new(),
            scanner: sdroxide_types::ScannerConfig::default(),
            view,
            peaks: spectrum_view::PeakHold::default(),
            spec_smooth: spectrum_view::SpectrumSmooth::default(),
            error: None,
            retry_at: None,
            retry_backoff: RETRY_MIN_S,
            cert_hold: false,
            radio_notice: None,
            sent_cfg: None,
            levels_sent_at: 0.0,
            floor_shift: std::cell::Cell::new(0.0),
            sent_uncovered: None,
            desired_cfg: None,
            desired_at: 0.0,
            sent_skim_view: None,
            desired_skim_view: None,
            desired_skim_view_at: 0.0,
            fit: Default::default(),
            digi_view_fit: None,
            last_spectrum_at: 0.0,
            wf_last_now: 0.0,
            wf_row_accum: 0.0,
            wf_now_pin: 0.0,
            trace_cache: spectrum_view::TraceCache::default(),
            spec3d: Default::default(),
            audio_devices: None,
            audio_devices_queried: false,
            // Asked for when the settings dialog opens, along with everything
            // else about the machine the radio is on — see
            // `SdroxideApp::ask_device`. Until then the interface list simply
            // does not offer SoapySDR, which is the safe way round: the list is
            // only ever read inside that dialog.
            soapy_supported: false,
            radio_audio_devices: None,
            // Believed until the far end says otherwise: the answer costs a
            // round trip, and greying the controls out until one arrives would
            // make every session start by looking like the old, local-only one.
            probes_answered: true,
            probe_waiting: 0,
            probe_wait_until: 0.0,
            settings_tab: SettingsTab::General,
            profile_name_edit: String::new(),
            profiles: Vec::new(),
            profile_apply_pending: false,
            settings_upload_tab: sdroxide_types::UploadTarget::QrzLogbook,
            ui_settings,
            applied_look: (ui_settings.theme, ui_settings.button_style, ui_settings.window_style),
            applied_ui_font: ui_settings.menu_font_size,
            applied_language: ui_settings.language,
            applied_smooth: ui_settings.waterfall_smooth,
            applied_map_relief: ui_settings.map_relief,
            speech: speech::SpeechRuntime::new(load_speech_settings(storage)),
            speech_voices: Vec::new(),
            alerts: alerts::AlertRuntime::station(load_alerts_settings(storage)),
            radio_cfg: None,
            sdrplay_wide_rate_hz: None,
            div_lender: None,
            converter_edit_hz: None,
            range_edit: None,
            rx_site_edit: None,
            serial_ports: Vec::new(),
            hpsdr_devices: Vec::new(),
            rtlsdr_devices: Vec::new(),
            rx888_devices: Vec::new(),
            airspyhf_devices: Vec::new(),
            elad_devices: Vec::new(),
            lime_devices: Vec::new(),
            airspy_devices: Vec::new(),
            hydrasdr_devices: Vec::new(),
            hackrf_devices: Vec::new(),
            sdrplay_devices: Vec::new(),
            fobos_devices: Vec::new(),
            perseus_devices: Vec::new(),
            iface_probed: None,
            soapy_devices: None,
            tci_test_result: None,
            icomnet_test_result: None,
            spyserver_test_result: None,
            kiwi_test_result: None,
            public_sdrs: None,
            show_public_sdrs: false,
            public_sdrs_asked: false,
            public_sdr_search: String::new(),
            // Both on: the point of the window is to show what is out there.
            public_sdr_nets_shown: [true; sdroxide_types::PublicSdrNetwork::ALL.len()],
            // On, because a full receiver is not a receiver an operator can
            // use, and the reason is still shown for the ones this hides.
            public_sdr_free_only: true,
            public_sdr_in_band: false,
            public_sdr_low_bw: false,
            public_sdr_map: false,
            public_sdr_map_state: Default::default(),
            on_public_sdr_cache: std::cell::Cell::new((f64::NEG_INFINITY, false)),
            smartsdr_devices: Vec::new(),
            smartsdr_test_result: None,
            pluto_devices: Vec::new(),
            pluto_test_result: None,
            seen_first_state: false,
            decim_asks: spectrum::DecimAsks::default(),
            show_memories: false,
            show_rds: false,
            show_drm: false,
            drm: None,
            drm_channel: sdroxide_types::DrmChannel::Msc,
            drm_const_req: None,
            drm_history: std::collections::VecDeque::new(),
            show_hd: false,
            hd: None,
            hd_history: std::collections::VecDeque::new(),
            rds_tab: rds::RdsTab::default(),
            rds: None,
            rds_log: std::collections::VecDeque::new(),
            rds_next_seq: 0,
            show_scanner: false,
            show_ism: false,
            ism_reports: Vec::new(),
            ism_status: None,
            ism_sort: ism::IsmSort::default(),
            ism_sort_desc: true,
            ism_sources: std::collections::BTreeMap::new(),
            ism_msgs: std::collections::HashMap::new(),
            ism_book_epoch: None,
            ism_show_unread: false,
            ism_open: std::collections::HashSet::new(),
            ism_show_known: true,
            ism_show_unknown: true,
            qo100_status: None,
            qo100_frame: None,
            hfdl_status: None,
            hfdl_map: crate::hfdl_map::HfdlMapState::default(),
            hfdl_filter: String::new(),
            hfdl_channels: load_hfdl_channels(storage),
            hfdl_band_shown: None,
            hfdl_band_seen: 0,
            hfdl_outputs_edit: None,
            hfdl_json_draft: None,
            filter_presets: load_filter_presets(storage),
            preset_edit: None,
            show_settings: false,
            settings_scroll_top: true,
            voice: sdroxide_types::VoiceStatus::default(),
            show_voice: false,
            voice_name_edit: None,
            tx_audio: tx_audio::TxAudioUi::new(storage),
            mode_popup_since: None,
            fft_popup_since: None,
            skimmer_popup_since: None,
            layers_popup_since: None,
            tone_popup_since: None,
            navtex_open: None,
            nr_popup_since: None,
            rec_popup_since: None,
            apf_popup_since: None,
            recording_stop_at: None,
            rec_clip: None,
            rec_gate_s: None,
            rec_gate: Default::default(),
            bw_popup_since: None,
            duplex_popup_since: None,
            rpt_tone_popup_since: None,
            // A station that keeps the band/mode selector docked gets it back
            // on the next start — per radio, and presentation only: the dock's
            // own width rule (`band_dock_room`) still decides whether there is
            // room for it this frame. (SWL users group, via sdroxide-brown.)
            band_docked: band_dock.contains_key(&radio_id),
            band_dock_visible: band_dock.get(&radio_id).copied().unwrap_or(false),
            workplaces: persist::load_workplaces(),
            workplace_track: Default::default(),
            aux_view: ViewState::default(),
            panel_window_pane: 0,
            // Where each tool window was left last time — in its own window or
            // in this one — so it opens there again.
            tool_windows: persist::load_tool_windows()
                .into_iter()
                .map(|(id, s)| (id, s.into()))
                .collect(),
            panel_floating: false,
            curtain_rise_at: None,
            digi_curtain_prev: 0.5,
            curtain_fall: None,
            last_voice_mode: Mode::Usb,
            panel_rolled: false,
            show_windows: false,
            workspaces: persist::load_workspaces(),
            workspace_name: String::new(),
            band_dock_room: None,
            cw_panel_floor: 0.0,
            cw_rows_below: 0.0,
            // Corrected on the first frame, once the viewport size is known.
            tier: crate::layout::Tier::Desktop,
            ptt: Default::default(),
            mem_name: String::new(),
            mem_folder_name: String::new(),
            mem_folder_edit: None,
            mem_folder_focus: false,
            mem_edit: None,
            mem_edit_focus: false,
            mem_clear_armed: None,
            skimmer_spots: Vec::new(),
            skimmer_active_at: std::collections::HashMap::new(),
            digi_decodes: Vec::new(),
            digi_decode_dials: Vec::new(),
            digi_status: None,
            text_tx: String::new(),
            qso_log: load_qso_log(storage),
            log_view: Default::default(),
            palette: Default::default(),
            show_check: false,
            welcome: Default::default(),
            session_qsos: 0,
            show_digi_settings: false,
            digi_cfg_edit: sdroxide_types::DigiConfig::default(),
            sstv: SstvUi::default(),
            rf_paint: RfPaintUi::default(),
            hell: Default::default(),
            fsq_target: String::new(),
            js8_target: String::new(),
            grid_looked_up: Default::default(),
            grid_lookup_at: 0.0,
            js8_last_sent: String::new(),
            fsq_contacts: fsq_load_contacts(),
            fsq_new_contact: String::new(),
            fsq_show_contacts: false,
            fsq_rx_images: Vec::new(),
            fsq_img_inbox: std::sync::Arc::new(std::sync::Mutex::new(None)),
            aprs_icons: crate::aprs_icons::AprsIcons::default(),
            aprs_map: crate::aprs_map::AprsMapState::default(),
            adsb_status: None,
            adsb_map: crate::adsb_map::AdsbMapState::default(),
            adsb_routes: crate::adsb_route::RouteBook::default(),
            adsb_coverage: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            adsb_range: Default::default(),
            adsb_log: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            adsb_tracks: Default::default(),
            adsb_wx: Default::default(),
            adsb_clouds: Default::default(),
            adsb_gain_note: None,
            adsb_filter: String::new(),
            show_adsb_setup: false,
            adsb_sort: panels::adsb::AdsbSort::default(),
            adsb_sort_desc: true,
            adsb_log_sort: panels::adsb::LogSort::default(),
            adsb_log_desc: true,
            adsb_log_day: None,
            adsb_log_week: false,
            adsb_log_shown: Vec::new(),
            adsb_graphs: crate::adsb_graphs::Graphs::default(),
            adsb_log_live: false,
            ais_status: None,
            ais_map: crate::ais_map::AisMapState::default(),
            ais_filter: String::new(),
            show_ais_setup: false,
            ais_sort: panels::ais::AisSort::default(),
            ais_sort_desc: true,
            vdl2_status: None,
            vdl2_filter: String::new(),
            vdl2_selected: None,
            vdl2_hold: None,
            show_vdl2_setup: false,
            vdl2_sort: panels::vdl2::Vdl2Sort::default(),
            vdl2_sort_desc: true,
            aprs_target: String::new(),
            aprs_draft: String::new(),
            tnc_target: String::new(),
            tnc_draft: String::new(),
            packet_target: String::new(),
            packet_via: String::new(),
            packet_draft: String::new(),
            packet_history: Vec::new(),
            packet_history_at: None,
            atchat_draft: String::new(),
            atchat_dm_tabs: Vec::new(),
            atchat_chat_tab: None,
            atchat_show_log: false,
            atchat_dm_seen: std::collections::HashMap::new(),
            atchat_dm_read: std::collections::HashMap::new(),
            atchat_img_at: 0,
            atchat_img_cache: std::collections::HashMap::new(),
            aprs_show_traffic: false,
            aprs_filter: String::new(),
            aprs_lat_buf: String::new(),
            aprs_lon_buf: String::new(),
            digi_cfg_seeded: false,
            rsid_click_pending: None,
            cw_macro_edit: false,
            text_macro_edit: false,
            cw_straight: false,
            cw_key_down: false,
            digi_tx_hz_edit: String::new(),
            digi_preview: None,
            digi_map_card_h: 0.0,
            map_view: Default::default(),
            band_conditions: None,
            band_conditions_fetch: None,
            band_conditions_due: 0.0,
            daylight: true,
            daylight_at: f64::NEG_INFINITY,
            show_bands: false,
            playback: playback::PlaybackUi::default(),
            wxsat: wxsat::WxsatUi::default(),
            sonde: sonde::SondeUi::default(),
            show_tx_window: false,
            digi_stations: Default::default(),
            digi_list_pins: Vec::new(),
            log_grid_cache: None,
            prop: Default::default(),
            prop_heat: Default::default(),
            night_shade: Default::default(),
            wspr_spots: Vec::new(),
            pi4_spots: Vec::new(),
            digi_hover_ll: None,
            digi_free_text: String::new(),
            flags: Default::default(),
            show_logbook: false,
            morse: morse::MorseState::new(load_morse_progress(storage)),
            mail: winlink::MailUi::default(),
            log_edit: None,
            spots: Vec::new(),
            net_status: None,
            spots_gen: 0,
            adopted_spots_gen: None,
            show_spots: false,
            spot_in_view_only: false,
            spots_map_view: Default::default(),
            spots_map_pick: Vec::new(),
            spots_map_cache: Default::default(),
            spots_list_focus: false,
            spot_search: String::new(),
            broadcast: load_broadcast_stations(),
            broadcast_spots: Vec::new(),
            tci_spots: Vec::new(),
            broadcast_minute: -1,
            // Kicked off at startup: the first run has no cached schedule, and
            // after that this only fires again when the season turns over.
            // One tab downloads for the whole station; the others read the
            // cache it fills.
            broadcast_fetch: if station_writer && ui_settings.broadcast_schedule_download {
                persist::spawn_schedule_fetch(false)
            } else {
                None
            },
            // One version check per start, from one tab for the whole
            // station — every tab is the same binary. Off when the operator
            // has switched the check off in Settings → UI.
            update_notice: None,
            update_fetch: if station_writer && ui_settings.update_check {
                persist::spawn_update_check()
            } else {
                None
            },
            broadcast_fetch_status: None,
            broadcast_checked_day: -1,
            net_cfg_edit: NetworkConfig::default(),
            net_cfg_seeded: false,
            rigctld_edit: sdroxide_types::RigctldConfig::default(),
            rigctld_seeded: false,
            wsjtx_edit: sdroxide_types::WsjtxConfig::default(),
            wsjtx_seeded: false,
            picup_edit: sdroxide_types::PictureUploadConfig::default(),
            picup_seeded: false,
            folders_edit: sdroxide_types::PictureFolders::default(),
            folders_seeded: false,
            picup_test_pending: None,
            picup_test: None,
            picup_last: None,
            rigctld_status: None,
            beast_edit: sdroxide_types::BeastConfig::default(),
            beast_seeded: false,
            beast_status: None,
            tci_srv_edit: sdroxide_types::TciServerConfig::default(),
            tci_srv_seeded: false,
            tci_srv_cfg: None,
            tci_srv_status: None,
            net_cluster_cmds: String::new(),
            net_rbn_cmds: String::new(),
            net_log: Vec::new(),
            login_tests: std::collections::HashMap::new(),
            login_tests_pending: std::collections::HashSet::new(),
            wavelog_probe: None,
            wavelog_retry_at: 0.0,
            wavelog_refused: std::collections::HashSet::new(),
            wavelog_sync: crate::app::persist::load_wavelog_sync(),
            wavelog_sync_at: 0.0,
            wavelog_sync_running: None,
            wavelog_sync_tally: Default::default(),
            wavelog_sync_status: None,
            wavelog_sync_request: std::cell::Cell::new(None),
            wavelog_resync_rx: None,
            wavelog_resync: None,
            wavelog_resync_answer: std::cell::Cell::new(None),
            adif_import_inbox: Arc::new(Mutex::new(None)),
            settings_import_inbox: Arc::new(Mutex::new(None)),
            settings_transfer_note: None,
            chirp_import_inbox: Arc::new(Mutex::new(None)),
            pending_lookups: Vec::new(),
            callsign_cache: Default::default(),
            pending_uploads: Vec::new(),
            show_awards: false,
            show_grid: false,
            grid_tracker: crate::app::grid_tracker::GridTracker::default(),
            awards_band: String::new(),
            awards_cache: None,
            awards_heat: None,
            worked_entities_cache: None,
            log_index_cache: None,
            help: crate::help::Help::default(),
            input: crate::input::InputRuntime::new(storage, egui_ctx),
            midi_in_ports: Vec::new(),
            midi_out_ports: Vec::new(),
            // The GPU resources are built on first open, not here: most
            // sessions never open this window.
            #[cfg(not(target_arch = "wasm32"))]
            solar: crate::solar3d::Solar3d::new(wgpu_render_state, solar3d_view),
            sat_cfg: Default::default(),
            sat_cfg_edit: Default::default(),
            sat_cfg_seeded: false,
            sat_track: None,
            show_sat: false,
            sat_win: Default::default(),
            sat_tab: sat::SatTab::default(),
            qo100_win: Default::default(),
            rotator_status: None,
            rot_cfg_edit: Default::default(),
            relay_status: Default::default(),
            relay_edit: Default::default(),
            relay_seeded: false,
            amp_status: Default::default(),
            amp_edit: Default::default(),
            amp_seeded: false,
            show_amp: false,
            amp_restored: false,
            amp_save_at: None,
            amp_meter: Default::default(),
            relay_devices: Vec::new(),
            rot_cfg_seeded: false,
            // Whatever this process is already on: the binary applies the
            // station's setting before the app is built, and a remote client
            // starts on the default until the station says otherwise.
            region_edit: sdroxide_types::region(),
            sat_ui: Default::default(),
            sat_sub_status: Vec::new(),
            wefax: Default::default(),
            oob_tx_ack: false,
            login: Default::default(),
            remote_access: persist::load_remote_access(),
            #[cfg(not(target_arch = "wasm32"))]
            remote_server: persist::load_remote_server(),
            #[cfg(not(target_arch = "wasm32"))]
            remote_status: None,
            focused: true,
            station_writer,
            view_key,
            shared_log: false,
            radio_id,
            radio_roster: Vec::new(),
            // Set by the shell, which is the only thing that knows whether it
            // was given a factory.
            can_add_radio: false,
            radio_tab_requests: Vec::new(),
            clip_peers: false,
            clip: None,
            radio_name_edit: None,
        }
    }

    /// Set the focus flag without side effects — used while a multi-radio
    /// session is being assembled, before there is a first frame.
    pub(crate) fn set_focused_flag(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Focus (or unfocus) this tab at runtime. Gaining focus reseeds the
    /// announcer — the backlog of state changes that happened in the
    /// background is where the radio *is*, not news to recite — and restores
    /// the window title this tab owns while it is up front.
    pub(crate) fn set_focused(&mut self, focused: bool, ctx: &egui::Context) {
        if self.focused == focused {
            return;
        }
        self.focused = focused;
        if focused {
            self.speech.announcer.reseed();
            if let Some(c) = &self.caps {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(crate::window_title(&c.label)));
            }
        } else {
            // Losing the keyboard with a bound control held must release it:
            // this radio stops polling the keyboard now (a visible pane still
            // draws, a hidden tab doesn't even do that), so the key-up would
            // never be seen. A stranded PTT is the failure this guards
            // against.
            let mut cmds = Vec::new();
            self.release_held_controls(&mut cmds);
            for c in cmds {
                self.ctrl.send(c);
            }
        }
    }

    /// Keep the operator's ctrl+plus / ctrl+minus zoom for next time
    /// (issue #425).
    ///
    /// egui owns the zoom factor and changes it on those keys without telling
    /// anybody, so it is compared with what the settings would put there: a
    /// difference is the operator zooming, and the part of it that is not the
    /// menu font size is stored. Another radio tab may already have stored it
    /// this frame, which is why a tab behind the shared value only catches up
    /// rather than writing the file again.
    pub(in crate::app) fn remember_ui_zoom(&mut self, ctx: &egui::Context) {
        let shared = crate::theme::ui_zoom();
        let zoom = ctx.zoom_factor() / crate::theme::ui_scale();
        if (zoom - shared).abs() > 1e-3 {
            crate::theme::set_ui_zoom(zoom);
            self.ui_settings.ui_zoom = crate::theme::ui_zoom();
            crate::app::persist::persist_ui_settings(&self.ui_settings);
        } else if (self.ui_settings.ui_zoom - shared).abs() > 1e-3 {
            self.ui_settings.ui_zoom = shared;
        }
    }

    /// Multi-radio: mark the logbook file as shared with other tabs.
    pub(crate) fn set_shared_log(&mut self, shared: bool) {
        self.shared_log = shared;
    }

    /// Multi-radio: the network spots and feed status this tab holds, and the
    /// generation they are at.
    pub(crate) fn spot_feed(&self) -> (u64, &[Spot], Option<&str>) {
        (self.spots_gen, &self.spots, self.net_status.as_deref())
    }

    /// Multi-radio: take the station radio's spots and feed status.
    ///
    /// Only the station radio's engine runs the feeds — a DX cluster login, an
    /// RBN socket and the reporters are things a station has one of — so every
    /// other tab's engine sends none, and a spot never reached the waterfall or
    /// the SPOTS list of any radio but the first (issue #410). `generation` is the
    /// station tab's own counter.
    pub(crate) fn adopt_spot_feed(
        &mut self,
        generation: u64,
        spots: &[Spot],
        status: Option<&str>,
    ) {
        self.adopted_spots_gen = Some(generation);
        self.spots = spots.to_vec();
        self.net_status = status.map(str::to_string);
    }

    /// Whether this tab is behind the station radio's spot generation `generation`.
    pub(crate) fn wants_spot_feed(&self, generation: u64) -> bool {
        self.adopted_spots_gen != Some(generation)
    }

    /// Whether this radio is on the air — the tab strip's TX badge.
    pub(crate) fn tab_tx_on(&self) -> bool {
        self.state.tx.ptt_on() || self.state.tx.tune
    }

    /// Whether this radio is transmitting, by our doing or by its own: a
    /// transceiver keyed at its microphone leaves our PTT alone, but its meters
    /// are those of a transmission all the same.
    pub(in crate::app) fn on_air(&self) -> bool {
        self.tab_tx_on() || self.meters.as_ref().is_some_and(|m| m.tx.is_some())
    }

    /// Whether this radio's engine reported a lost connection — the tab
    /// strip's warning badge.
    pub(crate) fn tab_error(&self) -> bool {
        self.error.is_some()
    }

    /// Whether the main receiver is muted — the one state both the MUTE
    /// button and the tab strip's mute chip show.
    pub(crate) fn tab_muted(&self) -> bool {
        self.state.rx[0].muted
    }

    /// The shell's word on the clipboard: whether another radio is open, and
    /// what the clipboard holds.
    pub(crate) fn set_clip(&mut self, peers: bool, clip: Option<Clip>) {
        self.clip_peers = peers;
        self.clip = clip;
    }

    /// What a copy takes from here: the active VFO's dial, the main
    /// receiver's mode and passband.
    pub(crate) fn clip_load(&self) -> Clip {
        let rx = &self.state.rx[0];
        Clip { hz: self.state.active_freq_hz(), mode: rx.mode, lo: rx.filter_lo, hi: rx.filter_hi }
    }

    /// Paste the clipboard on this radio: the mode first (it brings that
    /// mode's own settings and default passband), then the clipboard's
    /// passband over it, then the dial, on whichever VFO is active here.
    pub(crate) fn apply_clip(&mut self, c: Clip) {
        use sdroxide_types::{Command, RxId};
        self.ctrl.send(Command::SetMode { rx: RxId::Main, mode: c.mode });
        self.ctrl.send(Command::SetFilter { rx: RxId::Main, lo: c.lo, hi: c.hi });
        self.ctrl.send(Command::SetVfo { vfo: self.state.active_vfo, hz: c.hz });
    }

    /// The tab strip's mute toggle: the same per-receiver mute the MUTE
    /// button sends, so muting from either place lights both — and the
    /// engine, which owns the state, remembers it across restarts.
    pub(crate) fn set_tab_muted(&mut self, muted: bool) {
        self.ctrl.send(sdroxide_types::Command::SetMute { rx: sdroxide_types::RxId::Main, muted });
    }

    /// The browser's one-output rule: keep this radio's audio out of the
    /// page's single worklet while another tab is focused. Not the operator's
    /// mute — that is [`Self::set_tab_muted`].
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn mute_tab(&mut self, muted: bool) {
        self.ctrl.set_muted(muted);
    }

    /// The radio that has borrowed *this* one's receiver as its panadapter, if
    /// one has — named as the station numbers it, like everything in
    /// [`DeviceCaps`].
    ///
    /// From the engine's capabilities, so it says what is actually open rather
    /// than what has been typed into a dialog and not yet applied. The shell
    /// keeps such a radio off the tab strip: its front end belongs to the
    /// borrower, so it has nothing of its own to show.
    pub(crate) fn lent_to_radio(&self) -> Option<u32> {
        self.caps.as_ref()?.lent_to
    }

    /// Rebuild this radio's front end from its persisted configuration — the
    /// same thing Apply / reconnect does, asked for from outside the tab.
    /// Used when the radio this one borrowed as a panadapter receiver has been
    /// reconfigured on its own page.
    pub(crate) fn reopen_source(&mut self) {
        self.ctrl.reopen_source();
    }

    /// The radio *this* one is configured to borrow as its panadapter receiver,
    /// as its own station numbers it.
    ///
    /// From the configuration rather than the capabilities ([`Self::lent_to`]
    /// and [`Self::lent_to_radio`] read those): the question this answers is
    /// which radio's device this one will claim when it next opens, which is
    /// exactly the radio that has to be told to let go of it.
    pub(crate) fn pan_source_radio(&self) -> Option<u32> {
        self.ctrl.radio_config()?.panadapter.source_radio
    }

    /// The radio that has borrowed *this* one as its panadapter receiver, if
    /// one has. Read from the roster the shell publishes — a radio cannot see
    /// its own borrower any other way, the pairing being recorded on the
    /// borrower's side.
    pub(crate) fn lent_to(&self) -> Option<u32> {
        self.radio_roster.iter().find(|c| c.id == self.radio_id)?.attached_to
    }

    /// Whether sdroxide's link to this radio is open — what the top bar's LINK
    /// chip shows. `None` when there is no switch to draw: the roster is empty,
    /// the radio is at the far end of a station that holds no switch a client
    /// may throw, or its front end is lent out as somebody's panadapter
    /// receiver — the same radios the strip offers no switch for.
    ///
    /// Read from the shell's roster either way, so a radio of this machine's
    /// own and one at a station are answered the same: the shell is what knows
    /// which of the two this tab is, and it has already asked the station.
    ///
    /// Also `None` while the shell draws a row of tabs, which carry the rings
    /// themselves: the switch then has one place, on the radio's tab. The
    /// test is the shell's own for drawing the row (`MultiApp::strip_wanted`):
    /// more than one radio that is not lent out. A one-radio session has no
    /// row, and keeps the switch here.
    // Why: HDZ 2026-11-04: "im Wildtyp sind die Ringe eigentlich gar nicht da
    //      im Hauptpanel, so würde ich unseren Patch auch machen, die Ringe nur
    //      oben in den Tabs".
    pub(crate) fn own_link_state(&self) -> Option<bool> {
        let chip = self.radio_roster.iter().find(|c| c.id == self.radio_id)?;
        let tabs_shown = self.radio_roster.iter().filter(|c| c.attached_to.is_none()).count() > 1;
        (chip.switchable && chip.attached_to.is_none() && !tabs_shown).then_some(chip.enabled)
    }

    /// The other radios of the station this tab is connected to, and the
    /// address this tab itself is on — what the shell needs to put the rest of
    /// a station's radios in tabs beside it. Both empty for a local radio.
    pub(crate) fn peer_radios(&self) -> Vec<sdroxide_types::PeerRadio> {
        self.ctrl.peer_radios()
    }

    pub(crate) fn peer_url(&self) -> Option<String> {
        self.ctrl.peer_url()
    }

    /// The position of the switch the station at the far end holds for this
    /// radio, or `None` where it holds none. The shell asks once a frame and
    /// publishes the answer in the roster — see
    /// [`sdroxide_types::RadioController::station_power`].
    pub(crate) fn station_power(&self) -> Option<bool> {
        self.ctrl.station_power()
    }

    /// Ask that station to switch one of its radios on or off, by its own id.
    pub(crate) fn switch_station_radio(&mut self, id: u32, on: bool) {
        self.ctrl.switch_station_radio(id, on);
    }

    pub(crate) fn peer_name(&self) -> Option<String> {
        self.ctrl.peer_name()
    }

    /// The far station's first radio, as it numbers it — the one it will not
    /// let a client close.
    pub(crate) fn peer_first_radio(&self) -> Option<u32> {
        self.ctrl.peer_first_radio()
    }

    /// Whether the station this tab is connected to lets a client add radios to
    /// its roster and take them out again.
    pub(crate) fn station_roster_editable(&self) -> bool {
        self.ctrl.station_roster_editable()
    }

    /// Ask that station for another radio. What answers is its roster, which
    /// it announces to everyone on it — the new radio then arrives as one more
    /// of the station's, and the shell opens it beside this one.
    pub(crate) fn add_station_radio(&mut self, name: &str) {
        self.ctrl.add_station_radio(name);
    }

    /// Ask that station to take one of its radios — named as *it* numbers them
    /// — out of its roster.
    pub(crate) fn remove_station_radio(&mut self, id: u32) {
        self.ctrl.remove_station_radio(id);
    }

    /// Record the operator's name for one of that station's radios, in the
    /// roster where it lives.
    pub(crate) fn rename_station_radio(&mut self, id: u32, name: &str) {
        self.ctrl.rename_station_radio(id, name);
    }

    /// Whether the station has said this tab's radio is no longer one of its
    /// own — see [`sdroxide_types::RadioController::peer_removed`].
    pub(crate) fn peer_removed(&self) -> bool {
        self.ctrl.peer_removed()
    }

    /// This connection's station, as the sign-in keys it: every radio of one
    /// station shares a door.
    pub(crate) fn station_key(&self) -> String {
        self.ctrl.peer_url().map(|u| crate::login::station_key(&u)).unwrap_or_default()
    }

    /// Which radio this tab is, *as the station it belongs to numbers it*: the
    /// roster id for a radio on this machine, and the id in the address for one
    /// reached over the network.
    ///
    /// Not the tab's own id, which is this screen's bookkeeping — a connection
    /// is numbered from `REMOTE_TAB_ID_BASE` precisely so it cannot collide
    /// with the local roster. Anything comparing radios *within* a station —
    /// which of them has lent its receiver to which — has to speak the
    /// station's numbering, and pair this with [`Self::station_key`] so two
    /// stations' radio 2 are not taken for one.
    pub(crate) fn station_radio_id(&self) -> u32 {
        let Some(url) = self.ctrl.peer_url() else { return self.radio_id };
        // `…/ws` is the station's first radio; `…/ws/<n>` names one.
        url.trim_end_matches('/')
            .rsplit_once("/ws/")
            .and_then(|(_, id)| id.parse().ok())
            .unwrap_or(0)
    }

    /// Answer a sign-in challenge from what the operator has already given
    /// this station — or from what this device has kept — without drawing
    /// anything.
    ///
    /// For the tabs that are not on screen. They never run a frame, so their
    /// sign-in screen never runs either: a station's second radio would sit at
    /// a challenge nobody can see, staying unconnected until it was clicked,
    /// even though the operator signed in to that very station a moment ago.
    ///
    /// Returns whether this tab has an answer ready and is only waiting its
    /// turn at the station — a station judges one sign-in at a time. The shell
    /// keeps asking for frames while that is true, because a hidden tab has no
    /// other reason to be redrawn and its turn comes on somebody else's socket.
    pub(crate) fn poll_auth(&mut self) -> bool {
        let phase = self.ctrl.auth_phase();
        self.login.settle(&phase, &self.station_key());
        if !phase.is_pending() {
            return false;
        }
        if let Some(a) = self.login.answer_without_asking(&phase) {
            self.ctrl.send_auth(a.username, a.password);
            return false;
        }
        self.login.waiting_for_turn()
    }

    /// Line up the next redial after a connection has dropped.
    ///
    /// The wait carries a stagger of up to a second, spread by radio: a station
    /// of four radios loses all four sockets in the same instant, and four
    /// clients dialling back on the same millisecond arrive at a sign-in that
    /// judges one answer at a time and tells the other three to come back.
    fn arm_retry(&mut self, now: f64) {
        // Already lined up. A dropped link is often reported twice — the socket
        // errors and then closes — and neither the wait nor the backoff may be
        // charged for that twice.
        if self.retry_at.is_some() || !self.ctrl.can_reconnect() {
            return;
        }
        // A certificate nothing vouches for is refused every time, and a tab
        // redialling it every thirty seconds would only repaint the same
        // refusal under the card that asks the operator about it.
        if self.ctrl.untrusted_cert().is_some() {
            self.cert_hold = true;
            return;
        }
        let stagger = 0.25 * f64::from(self.radio_id % 4);
        self.retry_at = Some(now + self.retry_backoff + stagger);
        // Charged here rather than when the attempt goes out, so the *next*
        // wait is the longer one and pressing the button really does start
        // again from the bottom.
        self.retry_backoff = (self.retry_backoff * 2.0).min(RETRY_MAX_S);
    }

    /// Dial again now, whatever the clock says. The screen clears optimistically
    /// — the handshake finishes asynchronously, and a socket that fails again
    /// reports itself through the same event that put us here.
    fn reconnect_now(&mut self) {
        let now = crate::time::now_unix_f64();
        self.error = None;
        self.retry_at = None;
        self.cert_hold = false;
        self.frame = None;
        self.wide_frame = None;
        self.wide_grid = None;
        self.wide_guide = None;
        // The new session starts on the engine's own spectrum config, not the
        // one the old session was told. Forgetting what was sent is what makes
        // this frame's debounce push it again.
        self.sent_cfg = None;
        self.sent_uncovered = None;
        self.desired_cfg = None;
        if let Err(e) = self.ctrl.reconnect() {
            // Threw before the socket was even opened, so nothing is going to
            // report this one asynchronously — line the next attempt up here.
            self.error = Some(e);
            self.arm_retry(now);
        }
    }

    /// Trust the certificate this connection was refused for and dial again.
    fn trust_cert_and_reconnect(&mut self, sha256: &str) {
        if let Err(e) = self.ctrl.trust_cert(sha256) {
            // Still trusted for this run, only not remembered: worth saying,
            // not worth refusing to connect over.
            tracing::warn!("trusted certificate could not be saved: {e}");
        }
        self.retry_backoff = RETRY_MIN_S;
        self.reconnect_now();
    }

    /// Redial if the wait is up. Returns whether one is still pending, so the
    /// shell knows to keep asking for frames.
    ///
    /// Called for every tab, on screen or not: three of a station's four radios
    /// are behind the one being looked at, and a radio nobody is looking at has
    /// to come back on its own — there is no button there to press.
    pub(crate) fn poll_reconnect(&mut self) -> bool {
        // Held for a certificate that has since been trusted — on another tab
        // of the same station, most likely, since this one's own button dials
        // straight away. A station's tabs all meet the same certificate, and
        // the operator should have to look at it once, not once per radio.
        if self.cert_hold && self.ctrl.untrusted_cert().is_none() {
            self.retry_backoff = RETRY_MIN_S;
            self.reconnect_now();
        }
        let Some(at) = self.retry_at else { return false };
        let now = crate::time::now_unix_f64();
        // `>=` and the step-backwards guard together: this is a wall clock, and
        // an NTP correction must not park the next attempt hours in the future.
        if now >= at || now < at - RETRY_MAX_S {
            self.reconnect_now();
        }
        self.retry_at.is_some()
    }

    /// Detach from this radio: disconnect the engine, drop the audio streams,
    /// join the DSP thread. Tab close and app exit.
    pub(crate) fn shutdown_ctrl(&mut self) {
        self.ctrl.shutdown();
    }

    /// Open the Settings dialog on the Radio tab — where a freshly added
    /// radio, which has no interface yet, is configured.
    /// Point this radio at a configuration and reopen its interface.
    ///
    /// The same two calls Settings → Radio's "Apply / reconnect" makes, and for
    /// the same reason they are two: the configuration is what gets persisted,
    /// and the reopen is what makes it take effect without a restart. Works
    /// unchanged over a connection — the remote controller sends the whole
    /// block and asks for the reopen with it.
    pub(crate) fn apply_radio_config(&mut self, cfg: sdroxide_types::RadioConfig) {
        self.ctrl.set_radio_config(cfg);
        self.ctrl.reopen_source();
    }

    pub(crate) fn open_radio_settings(&mut self) {
        self.reseed_tci_form();
        self.show_settings = true;
        self.settings_tab = SettingsTab::Radio;
    }

    /// Open the Settings dialog on the Servers tab — where the radio picker of
    /// the TCI server section lands the operator on another radio.
    pub(crate) fn open_servers_settings(&mut self) {
        self.reseed_tci_form();
        self.show_settings = true;
        self.settings_tab = SettingsTab::Servers;
    }

    /// Put the TCI server form back on the config this radio's engine last
    /// announced, dropping what was typed and never applied.
    /// Why: the form was seeded once per tab and kept every unapplied tick for
    ///      good, so a radio reached through the picker showed Aktivieren for a
    ///      server that was off, or off for one that was listening (Befund
    ///      2026-11-16). Called where the dialog closes and where the shell
    ///      opens it on another tab — that tab's closed-dialog pass may not
    ///      have run, as it was not on screen.
    pub(crate) fn reseed_tci_form(&mut self) {
        if let Some(c) = &self.tci_srv_cfg {
            self.tci_srv_edit = c.clone();
        }
    }

    /// This radio's TCI server for the roster (see [`RadioChip::tci`]).
    pub(crate) fn tci_brief(&self) -> Option<TciBrief> {
        let cfg = self.tci_srv_cfg.as_ref()?;
        let failed = self.tci_srv_status.as_ref().is_some_and(|s| !s.running && s.error.is_some());
        Some(TciBrief { enabled: cfg.enabled, port: cfg.port, failed: cfg.enabled && failed })
    }

    /// This radio's rigctld server for the roster (see [`RadioChip::rigctld`]).
    pub(crate) fn rigctld_brief(&self) -> Option<TciBrief> {
        if !self.rigctld_seeded {
            return None;
        }
        let cfg = &self.rigctld_edit;
        let failed = self.rigctld_status.as_ref().is_some_and(|s| !s.running && s.error.is_some());
        Some(TciBrief { enabled: cfg.enabled, port: cfg.port, failed: cfg.enabled && failed })
    }

    /// Close the Settings dialog — the shell moves it to another tab when the
    /// operator switches radios from inside it.
    pub(crate) fn close_settings(&mut self) {
        self.show_settings = false;
    }

    /// The shell's per-frame publication of the radio roster (see
    /// [`SdroxideApp::radio_roster`]).
    pub(crate) fn set_radio_roster(&mut self, roster: Vec<RadioChip>) {
        self.radio_roster = roster;
    }

    /// Whether the shell can open a radio attached to this machine (see
    /// [`SdroxideApp::can_add_radio`]). Set once, when the session is
    /// assembled.
    pub(crate) fn set_can_add_radio(&mut self, can: bool) {
        self.can_add_radio = can;
    }

    /// How the connection the Remote tab asked for went (see
    /// [`SdroxideApp::remote_status`]). Success is reported on the tab as well
    /// as by the new radio appearing, because the operator may well be looking
    /// at the dialog rather than at the strip behind it.
    ///
    /// Native only, like the Remote tab itself.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_remote_status(&mut self, status: Result<String, String>) {
        self.remote_status = Some(status);
    }

    /// Drain the radio-management requests the settings dialog queued this
    /// frame (see [`SdroxideApp::radio_tab_requests`]).
    pub(crate) fn take_radio_tab_requests(&mut self) -> Vec<RadioTabRequest> {
        std::mem::take(&mut self.radio_tab_requests)
    }

    /// Put a message in this tab's dismissable notice banner. The shell uses
    /// it for failures that have no strip to appear in (adding a radio while
    /// the main window's tab area is hidden).
    pub(crate) fn show_notice(&mut self, text: String) {
        self.radio_notice = Some(text);
    }

    /// Whether this radio has a transmitter at all.
    ///
    /// `tx_channels == 0` is how a receive-only interface says so — an RTL
    /// dongle, a SpyServer, a HackRF nobody armed — and it is the same field
    /// the engine's own transmit gate reads, so a control this answers `false`
    /// for could not have keyed anything anyway. Greying it out is what makes
    /// that visible before it is pressed instead of after.
    ///
    /// No capabilities yet reads as "cannot", matching the rest of the window:
    /// the top bar leaves its PTT out until the engine has said what it has.
    pub(in crate::app) fn tx_capable(&self) -> bool {
        self.caps.as_ref().is_some_and(|c| c.is_transmit_capable())
    }

    /// Whether the band/mode menu marks which modes transmit. Not transmitter
    /// chrome, so the radio-only question is the right one here: the menu is
    /// where a mode is *chosen*, each chip carries its own mode's answer, and
    /// the mode in use has no say in what the others can do. On a radio that
    /// cannot transmit at all, nothing is marked.
    pub(in crate::app) fn marks_tx_modes(&self) -> bool {
        self.tx_capable()
    }

    /// Whether the **station chrome** may offer a transmitter on this screen.
    ///
    /// Two separate questions, and both have to be asked. A radio that cannot
    /// transmit (an SDR dongle, a public SDR, the ATS Mini) has no business
    /// showing a PTT. So has a **mode that is receive-only by design**, whatever
    /// the radio can do — WEFAX, NAVTEX, ADS-B, ACARS and the rest. The
    /// strip asked only the first, so tuning to a weather fax put a PTT, a Drive
    /// slider and a Tune chip on the screen on a broadcast frequency: a
    /// transmitter that could be keyed with nothing to modulate, on a channel
    /// where keying it is not allowed (issue #239).
    pub(in crate::app) fn tx_chrome_ok(&self) -> bool {
        tx_chrome_ok(self.tx_capable(), self.state.rx[0].mode)
    }

    /// The CW tone being copied, in Hz — the cursor the CW panel moves and the
    /// pitch the engine keeps the passband centred on.
    ///
    /// The controller's figure where there is one, because the operator moves
    /// it by clicking the waterfall; the stored default only stands in before
    /// the CW engine has reported. Same rule as the engine's own
    /// `cw_pitch_hz`, and the two have to agree or the readout and the
    /// passband would disagree about where the signal is.
    pub(in crate::app) fn cw_pitch_hz(&self) -> f32 {
        self.digi_status.as_ref().map_or(self.digi_cfg_edit.cw_pitch_hz, |s| s.audio_hz)
    }

    /// The frequency actually being worked, which in CW and the digital modes
    /// is not the dial: the receiver's cursor sits an audio offset away from
    /// it, and both ends of the contact are on *that* frequency.
    ///
    /// The number to log and to quote on the air. A CW dial reads a
    /// sidetone-pitch (700 Hz, usually) below the signal being copied and
    /// keyed; RTTY reads a tone pair — a couple of kilohertz — below its mark.
    /// See [`Mode::on_air_hz`](sdroxide_types::Mode::on_air_hz).
    pub(in crate::app) fn on_air_freq_hz(&self) -> f64 {
        let audio_hz = self.digi_status.as_ref().map_or(0.0, |s| s.audio_hz);
        self.state.rx[0].mode.on_air_hz(self.state.rx_freq_hz(), audio_hz)
    }

    /// What this radio should be called while the operator hasn't named it:
    /// the interface it runs, read from the capabilities the engine reported —
    /// so the name follows a reconfiguration by itself. `None` while there is
    /// no interface to name it after (a fresh tab on the stand-in source, or
    /// no capabilities yet), where the shell falls back to a neutral
    /// "Radio N" — deliberately not "New radio", because the stand-in is also
    /// what a fully configured radio runs on while it is unreachable.
    pub(crate) fn interface_name(&self) -> Option<String> {
        let caps = self.caps.as_ref()?;
        Some(match caps.driver.as_str() {
            "none" => return None,
            "cat" => "CAT".into(),
            "hpsdr" => tr!("app-hpsdr"),
            "tci" => "TCI".into(),
            "smartsdr" => "SmartSDR".into(),
            "pluto" => "PlutoSDR".into(),
            "rtlsdr" => tr!("app-rtl-sdr"),
            // Named apart from the USB one: on a station with both, which tab
            // is the dongle on the mast is exactly what needs telling apart.
            "rtltcp" => tr!("app-rtl-sdr-rtl-tcp"),
            // The two SpyServer interfaces are named apart for the same
            // reason: which tab is the low-bandwidth one is the thing an
            // operator running both needs to see at a glance.
            "spyserver" => "SpyServer".into(),
            "spyserver-vfo" => tr!("app-spyserver-vfo"),
            "rx888" => "RX-888".into(),
            // Distinct from the `"airspy"` arm below, which is SoapySDR's
            // driver for the R2 and Mini — a different radio entirely.
            "airspyhf" => tr!("app-airspy-hf"),
            "sdrplay" => tr!("app-sdrplay"),
            // One tab for the whole radio on an FDM-DUO: the USB receiver, the
            // CAT link and the transmit sound card.
            "elad" => tr!("app-elad"),
            // A SoapySDR device reports its Soapy driver name — the most
            // specific interface name there is. The common ones get their
            // proper spelling; the list is open-ended, so anything else is
            // capitalised as-is.
            "hackrf" => "HackRF".into(),
            "lime" => "LimeSDR".into(),
            "airspy" => tr!("app-airspy"),
            "sx" => tr!("app-sxceiver"),
            "uhd" => tr!("app-usrp"),
            other => {
                let mut c = other.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    None => return None,
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {

    /// **A receive-only mode shows no transmitter**, whatever the radio can do.
    ///
    /// This is issue #239: tuned to a weather fax on 3855 kHz — a broadcast
    /// frequency where keying is not allowed — the strip still offered a PTT, a
    /// Drive slider and a Tune chip, because the gate asked only "can this radio
    /// transmit?" and never "does this mode transmit at all?". The operator was
    /// one click from keying a transmitter with nothing to modulate, on a
    /// channel where the answer to that is never.
    #[test]
    fn a_receive_only_mode_has_no_transmitter_in_the_chrome() {
        use sdroxide_types::Mode;
        for mode in [Mode::Wefax, Mode::Navtex, Mode::Adsb, Mode::Acars] {
            assert!(mode.is_rx_only(), "{mode:?} is not receive-only after all");
            assert!(!tx_chrome_ok(true, mode), "{mode:?} would show a PTT");
        }
        assert!(tx_chrome_ok(true, Mode::Ft8), "a transmitting mode keeps its PTT");
        assert!(tx_chrome_ok(true, Mode::Usb));
        assert!(!tx_chrome_ok(false, Mode::Usb), "a receive-only radio has none either");
    }

    /// **The strip must ask the mode-aware question, not the radio one.**
    ///
    /// A scan rather than a behaviour test because the fault was not in a
    /// function but in nine call sites that each asked the wrong half of the
    /// question: one of them coming back is enough to put a PTT on a fax
    /// channel again, and no unit test would notice.
    #[test]
    fn the_station_chrome_never_asks_the_mode_blind_question() {
        for file in ["top_bar.rs"] {
            let path = format!("{}/src/app/{file}", env!("CARGO_MANIFEST_DIR"));
            let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert!(
                !src.contains("self.tx_capable()"),
                "{file} gates transmitter chrome on the radio alone — use tx_chrome_ok()"
            );
        }
    }
    use super::*;

    /// Press a chip drawn inside a `Ui` that is enabled or not, and report
    /// whether the press reached it. Two passes: the first tells egui where the
    /// chip is, the second aims at it.
    fn press_chip(enabled: bool) -> bool {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0));
        let draw = |ui: &mut egui::Ui| {
            ui.add_enabled_ui(enabled, |ui| crate::chrome::chip(ui, false, "REPLY")).inner
        };

        let mut at = egui::Pos2::ZERO;
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            at = draw(ui).rect.center();
        })
        .drop_without_applying_deltas();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let mut clicked = false;
        for events in [vec![egui::Event::PointerMoved(at), button(true)], vec![button(false)]] {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            ctx.run_ui(input, |ui| clicked |= draw(ui).clicked()).drop_without_applying_deltas();
        }
        clicked
    }

    /// Every transmit control greyed out for a receive-only radio is greyed the
    /// same way — drawn inside a disabled `Ui` — so this is the one mechanism
    /// all eleven operating panels rest on. A chip that merely *looked* dead
    /// while still reporting clicks would key a QSO from a panel that says it
    /// cannot, so pin it here rather than eleven times over.
    #[test]
    fn a_control_in_a_disabled_ui_cannot_be_clicked() {
        assert!(press_chip(true), "the same press has to work when the radio can transmit");
        assert!(!press_chip(false), "a greyed transmit control took a click");
    }
}
