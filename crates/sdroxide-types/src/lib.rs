//! Core domain vocabulary shared by every sdroxide component, native and WASM.
//!
//! This crate must stay free of I/O, threads, and native-only dependencies:
//! it compiles for `wasm32-unknown-unknown`.

mod access;
mod adsb;
mod ais;
mod alert;
mod amp;
mod aprs;
mod atchat;
mod audio;
mod awards;
mod band;
mod band_segments;
mod bandplan;
mod biquad;
pub mod broadcast;
mod callsign;
mod caps;
mod chirp;
mod command;
mod contacts;
mod controller;
mod digi;
mod drm;
mod entity;
mod entity_flags;
mod fsk441;
mod fst4;
mod geo;
mod hd;
mod hfdl;
mod ibp;
mod input;
mod ism;
mod js8;
mod jtty;
mod limerfe;
mod memory;
mod meters;
mod mode;
mod morse_trainer;
mod netcfg;
mod pi4;
mod pictures;
mod picupload;
pub mod playback;
mod probe;
mod profile;
mod prop_store;
mod propagation;
pub mod publicsdr;
mod q65;
mod qo100;
mod radio;
mod rds;
pub mod region;
mod relay;
mod repeater;
mod rifp;
mod rigctld;
mod rotator;
mod rsid;
mod satcfg;
mod satlock;
mod scanner;
mod skimmer;
mod sonde;
pub mod sonde_export;
pub mod sonde_online;
mod spectrum;
mod speech;
mod spot;
mod sstv;
pub mod standard_memories;
mod state;
mod station;
mod tciserver;
pub mod text;
mod tnc;
mod tone;
mod tx_voice;
mod ui;
mod vdl2;
mod voice;
mod wavelog;
mod wefax;
mod winlink;
mod wsjtx;
mod wspr;
mod wxsat;

pub use access::{
    AUTH_BUSY, AUTH_REFUSED, AuthPhase, RemoteAccess, RemoteServer, is_auth_busy, is_loopback_host,
    is_loopback_origin,
};
pub use adsb::{
    ADSB_DROP_LIST_S, ADSB_DROP_MAP_S, ADSB_FREQ_HZ, ADSB_GOOD_RATE_HZ, ADSB_HISTORY_POINTS,
    ADSB_MAX_AIRCRAFT, ADSB_MAX_RATE_HZ, ADSB_MIN_RATE_HZ, ADSB_POSITION_RATE_HZ, ADSB_RX_WINDOW_S,
    ADSB_TRACK_MAX, ADSB_VECTOR_MINUTES, AdsbAircraft, AdsbAvionics, AdsbFeed, AdsbSettings,
    AdsbSource, AdsbStatus, BeastConfig,
};
pub use ais::{
    AIS_ALL_CHANNELS, AIS_BIT_RATE, AIS_CHANNEL_A_HZ, AIS_CHANNEL_B_HZ, AIS_CHANNEL_SPACING_HZ,
    AIS_DROP_LIST_S, AIS_DROP_MAP_S, AIS_GOOD_SPS, AIS_MAX_VESSELS, AIS_MIN_RATE_HZ,
    AIS_PLAN_CENTER_HZ, AIS_THRESHOLD_DB, AIS_TRACK_MAX, AIS_TRAIL_MINUTES, AIS_VECTOR_MINUTES,
    AisChannelStatus, AisKind, AisSettings, AisStatus, AisVessel, MMSI_MID_MAX, MMSI_MID_MIN,
    aid_type_label, mmsi_is_identity, nav_status_label, ship_type_hazard, ship_type_label,
};
pub use alert::{AlertEvent, AlertEvents, AlertReply, AlertRule, AlertSettings, AlertSound};
pub use amp::{
    AMP_BAUD_RATES, AmpAction, AmpAlerts, AmpConfig, AmpGauge, AmpLevel, AmpLimits, AmpModel,
    AmpReadings, AmpStatus, AtuNetwork, AtuReadout, AtuScale, TUNE_HISTORY, TUNE_RESULT_BYPASSED,
    TUNE_RESULT_TUNED, TuneRecord, amp_band_label,
};
pub use aprs::{
    APRS_MESSAGE_MAX, APRS_MSG_RETRIES, APRS_STATION_MAX, APRS_TRACK_MAX, APRS_TRAFFIC_MAX,
    AprsEntryKind, AprsMessage, AprsMsgState, AprsPosition, AprsStation, AprsStatus, AprsSymbol,
    AprsSymbolKind, AprsTraffic, AprsWeather,
};
pub use atchat::{AtChatChatLine, AtChatFile, AtChatRosterEntry, AtChatStatus, AtChatTransfer};
pub use audio::AudioRouting;
pub use awards::{
    Awards, Coverage, EntitySlot, Highlight, LogIndex, Novelty, Status as AwardStatus, US_STATES,
    compute_awards, counts, coverage_counts, entity_coverage, entity_name,
};
pub use band::Band;
pub use band_segments::{
    APRS_DIALS, DigiChannel, DigiPreset, FSQ_DIALS, FT2_DIALS, FT4_DIALS, FT8_DIALS,
    FT8_DXPED_DIALS, FT8_VHF_DIALS, JS8_DIALS, PSK_DIALS, PSK_RANGES_R1, PSK_RANGES_R23,
    RIFP_CALLING, RTTY_DIALS, RTTY_RANGES_R1, RTTY_RANGES_R23, SEGMENTS_R1, SEGMENTS_R2,
    SEGMENTS_R3, SSTV_DIALS, Segment, SegmentKind, WSPR_DIALS, aprs_dial, aprs_dial_in,
    digi_channels, digi_channels_for, digi_channels_in, digi_channels_in_region, digi_presets,
    is_aprs_channel, is_auto_digi, is_cw_segment, is_digi_segment, is_psk_segment,
    is_psk_segment_in, is_rtty_segment, is_rtty_segment_in, psk_ranges, psk_ranges_in, rtty_ranges,
    rtty_ranges_in, segment_kind_at, segment_kind_at_in, segments, segments_in, set_digi_presets,
    span_within_segment, span_within_segment_in, sstv_dials_in,
};
pub use bandplan::{BandPlan, BandPlanError, RegionPlan, band_plan, set_band_plan};
pub use biquad::BiquadCoeffs;
pub use broadcast::{BroadcastStation, BroadcastStations};
pub use callsign::{CallsignInfo, LoginTarget, LoginTestResult, UploadResult, UploadTarget};
pub use caps::{DeviceCaps, DeviceSetting, Direction, GainElement, GainUnit, SettingKind};
pub use chirp::{chirp_csv_to_memories, memories_to_chirp_csv};
pub use command::Command;
pub use contacts::FsqContact;
pub use controller::{AudioDevices, PeerRadio, RadioController, RadioEvent};
pub use digi::{
    ACARS_MESSAGE_MAX, AcarsMessage, AcarsStatus, CONTEST_SERIAL_MAX, ClockHealth, ContestMode,
    CwMacro, CwStatus, Decode, DecodeSort, DigiConfig, DigiStatus, DominoMode, DxpedMode,
    FOX_MAX_SLOTS, FOX_ZONE_MAX_HZ, FoxCaller, FreeDvStation, FsqHeard, FsqMsg, Ft8Depth,
    HOUND_ZONE_MAX_HZ, HellVariant, MfskMode, Mt63Mode, NAVTEX_MESSAGE_MAX, NAVTEX_TONE_HZ,
    NavtexMessage, NavtexStatus, PACKET_HEARD_MAX, PACKET_TERM_LINE_MAX, PACKET_TERM_MAX,
    PacketBaud, PacketHeard, PacketLink, PacketLinkOwner, PacketStatus, PacketTermKind,
    PacketTermLine, PskCoded, PskFamily, PskModulation, PskSpeed, QsoLive, QsoRecord, QsoStep,
    QueuedCall, RTTY_CENTER_HZ, RadeStatus, SstvStyle, TX_AUDIO_LEVEL_MIN, TX_AUDIO_LEVEL_MIN_DB,
    ThorMode, TranscriptLine, WsprRadio, adif_band, adif_records, adif_to_qso_log,
    adif_to_qso_log_counting_swl, clock_health, cq_is_for_us, digi_decode_to_adif_record,
    digi_decodes_to_adif, digi_decodes_to_csv, eu_vhf_rs, fmt_report, next_contest_serial,
    qso_log_to_adif, qso_log_to_text, qso_to_adif_record, tx_level_db, tx_level_from_db,
    utc_ymd_hms, worked_before, ymd_hms_to_unix,
};
pub use drm::{
    DrmChannel, DrmCodec, DrmConstellation, DrmRobustness, DrmService, DrmStatus, DrmSync, DrmTime,
    spectrum_occupancy_khz,
};
pub use entity::{
    EntityInfo, EntityPlace, all_entities, resolve_callsign, resolve_place, resolve_prefix,
};
pub use fsk441::Fsk441Period;
pub use fst4::Fst4Period;
pub use geo::{
    bearing_deg, distance_km, great_circle_points, grid_bearing, grid_distance_km, grid_to_latlon,
    grid4, latlon_to_grid,
};
pub use hd::{HdAudioService, HdRadioStatus};
pub use hfdl::{
    HFDL_ACARS_DEPTH, HFDL_ACTIVE_FRESH_S, HFDL_AIRCRAFT_KEEP_S, HFDL_AIRCRAFT_MAX,
    HFDL_AIRFRAMES_HOST, HFDL_AIRFRAMES_PORT, HFDL_BUILTIN_STATIONS, HFDL_BUILTIN_TABLE_VERSION,
    HFDL_DEFAULT_HZ, HFDL_LANE_MARGIN_HZ, HFDL_LANE_RATE_HZ, HFDL_LAST_TEXT_MAX, HFDL_LOG_DEPTH,
    HFDL_MAX_CHANNELS, HFDL_MAX_SPAN_HZ, HfdlAcars, HfdlAircraft, HfdlChannelStatus, HfdlDecode,
    HfdlFix, HfdlFollow, HfdlFollowState, HfdlLanePlan, HfdlMotion, HfdlOutputStatus, HfdlOutputs,
    HfdlSettings, HfdlStation, HfdlStationFreq, HfdlStatus, hfdl_acars_label_name,
    hfdl_builtin_plan_khz, hfdl_builtin_stations, hfdl_lane_plan, hfdl_motion, hfdl_nearby_khz,
    hfdl_plan_khz, hfdl_stations_on, hfdl_target_ok, hfdl_utc_dt, hfdl_working_khz,
};
pub use ibp::{
    Active as IbpActive, BANDS as IBP_BANDS, BEACONS as IBP_BEACONS, Beacon as IbpBeacon,
    CYCLE_SECONDS as IBP_CYCLE_SECONDS, IbpBand, SLOT_SECONDS as IBP_SLOT_SECONDS,
    active_at as ibp_active_at, seconds_left_in_slot as ibp_seconds_left, slot_at as ibp_slot_at,
};
pub use input::{
    Action, ActionInput, ActionKind, BindingTuning, ButtonMode, InputSettings, KeyBinding,
    KeyChord, MidiBinding, MidiMsg, MidiMsgKind, MidiSettings, MouseButton, MouseButtonBinding,
    RelativeMode, TMATE2_TUNE_STEPS, Tmate2Backlight, Tmate2Binding, Tmate2Control, Tmate2ModeKind,
    Tmate2Settings, Tmate2TxReadout, WheelAction, WheelSettings,
};
pub use ism::{
    ISM_MAX_DEVICES_DEFAULT, ISM_THRESHOLD_DB_DEFAULT, IsmBurst, IsmBurstClass, IsmCandidate,
    IsmChannelStatus, IsmFamily, IsmLedger, IsmProtocol, IsmQuantity, IsmReading, IsmReport,
    IsmSettings, IsmSource, IsmStatus, RTL433_BAND_LABELS, RTL433_BANDS_DEFAULT,
    RTL433_BANDWIDTH_AUTO, RTL433_BANDWIDTH_MIN_HZ, RTL433_BANDWIDTHS, RTL433_BURST_SNR_DEFAULT_DB,
    RTL433_BURST_SNR_RANGE_DB, Rtl433Settings, Rtl433Status,
};
pub use js8::{
    HB_BAND_HI_HZ, HB_BAND_LO_HZ, HB_SLOT_HZ, JS8_AUTO_REPEAT_MAX, JS8_AUTO_RULES_MAX,
    Js8AutoPending, Js8AutoReplyTo, Js8AutoRule, Js8FrameInfo, Js8FrameKind, Js8Heard, Js8Msg,
    Js8Speed, Js8Status, js8_group_normalize, js8_group_valid, js8_normalize_text,
};
pub use jtty::{JTTY_MESSAGE_MAX, JttyMessage, JttyStatus};
pub use limerfe::{
    LimeRfeConfig, RFE_ATTEN_MAX_STEPS, RFE_ATTEN_STEP_DB, RFE_BAUD, RFE_BUFFER_SIZE,
    RFE_I2C_ADDRESS, RfeChannel, RfeLink, RfeMode, RfeModeControl, RfePort, channel_for,
    resolve as rfe_resolve, rx_port_check, tx_port_check,
};
pub use memory::{BandStackEntry, MemoryChannel, MemoryFolder, MemorySort, RttyMemory};
pub use meters::{
    Meters, OVERLOAD_FRACTION, POWER_METER_FULL_SCALES_W, PowerCalibrationPoint,
    PowerMeterCalibration, PsMeter, TxMeters, TxTelemetry,
};
pub use mode::{
    AgcMode, CustomFilterPreset, Mode, NrEngine, NrLevel, NrStrength, SlotTiming,
    filter_presets_with,
};
pub use morse_trainer::{ADVANCE_RUN, Answer, KOCH_ORDER, MorseProgress, START_UNLOCKED};
pub use netcfg::{
    ClusterConfig, Credentials, FeedConfig, FreeDvReporterConfig, LookupProvider, NetworkConfig,
    PskConfig, RbnConfig, WsprNetConfig,
};
pub use pi4::{BURST_S as PI4_BURST_S, Pi4Spot, Pi4Status, SLOT_S as PI4_SLOT_S};
pub use pictures::{
    IMAGE_NAME_MAX, IMAGE_PAGE_MAX, IMAGE_SLOT_THUMB_EDGE, IMAGE_SLOTS, IMAGE_SOURCE_MAX_EDGE,
    IMAGE_THUMB_EDGE, IMAGE_UPLOAD_MAX, ImageEntry, ImageKind, ImageListing, ImagePresets,
    ImageSlotInfo, PictureFolders, received_at, safe_name,
};
pub use picupload::{
    FtpSecurity, PictureUploadConfig, PictureUploadStatus, TlsVerify, UploadFormat, UploadNaming,
    format_fingerprint, normalize_fingerprint,
};
pub use playback::{
    PlaybackCommand, PlaybackStatus, RecordingFile, RecordingListing, RecordingStamp,
};
pub use probe::{DeviceProbe, ProbeAnswer, ProbeTest, ReportKind, TestKind};
pub use profile::{ModeProfile, ModeProfiles};
pub use prop_store::{PropSources, PropStore};
pub use propagation::{
    BandPlane, DEFAULT_HALFLIFE_S as PROP_DEFAULT_HALFLIFE_S, DEFAULT_HM_KM, GRID_CELLS,
    GRID_H as PROP_GRID_H, GRID_W as PROP_GRID_W, MAX_HOP_KM, MAX_HOPS, MIN_MUF_PATH_KM,
    MIN_MUF_PATHS, PropField, PropMuf, PropObservation, PropPath, PropSource, REF_TX_DBM,
    SPLAT_SIGMA_KM, cell_center, cell_of, fof2_floor_mhz, margin_db, muf3000_floor_mhz,
    obliquity_factor,
};
pub use publicsdr::{PublicSdrDirectory, PublicSdrEntry, PublicSdrNetwork};
pub use q65::Q65Mode;
pub use qo100::{QO100_BEACON_HZ, Qo100Settings, Qo100Status};
pub use radio::{
    AirspyConfig, AirspyDevice, AirspyGain, AirspyHfConfig, AirspyHfDevice, AirspyHfModel,
    AudioRoute, Backend, BandDriveTrim, CAT_IQ_DC_BLOCK_MAX_HZ, CAT_IQ_RATES, CAT_SCOPE_MIN_BAUD,
    CONVERTER_OFFSET_MAX_HZ, CONVERTER_PRESETS, CatConfig, CatFamily, ConverterTx, CwKeying,
    DIV_FREEZE_ELEMENT, DIV_MODE_ELEMENT, DIV_RATE_ELEMENT, DIV_RESET_ELEMENT, DIV_TAPS_ELEMENT,
    DIVERSITY_MAX_TAPS, DigiMode, DiversityMode, ELAD_ATTENUATOR_DB, ELAD_CAT_BAUDS,
    ELAD_DEFAULT_CAT_BAUD, ELAD_DEFAULT_RATE_HZ, ELAD_SAMPLE_RATES, EladAntenna, EladConfig,
    EladDevice, EladTxInput, ExternalPtt, FREQ_RANGE_MAX_HZ, FobosConfig, FobosDevice, FobosPort,
    HackRfConfig, HackRfDevice, HpsdrConfig, HpsdrDevice, HpsdrFilterBoard, HpsdrIoRxInput,
    HpsdrOcPlan, HpsdrOcRow, HydraSdrConfig, HydraSdrDevice, HydraSdrGain, HydraSdrPort, IcomModel,
    IcomNetConfig, IcomRxSource, IcomScopeSpan, IfModeClass, KenwoodSend, KiwiConfig,
    LimeAuxConfig, LimeAuxRole, LimeConfig, LimeDevice, LineState, MAX_TRANSVERTERS, ModeControl,
    PANADAPTER_OFFSET_MAX_HZ, PanadapterAudio, PanadapterConfig, PanadapterTap, Parity,
    PerseusConfig, PerseusDevice, PlutoAgc, PlutoAuxConfig, PlutoConfig, PlutoDevice, PlutoDuplex,
    PlutoPtt, PttMethod, QMX_IQ_OFFSET_HZ, QMX_IQ_RATE_HZ, RS_HFIQ_CAT_BAUD, RadioConfig,
    RtlSdrAgc, RtlSdrConfig, RtlSdrDevice, RtlSdrHfMode, RtlTcpConfig, Rx888Config, Rx888Device,
    RxSite, SdrPlayAgc, SdrPlayConfig, SdrPlayDevice, SdrPlayDuo, SdrPlayDuoRole, SdrPlayDuoTuner,
    SdrPlayHdrBw, SdrPlayModel, SerialConfig, SmartSdrConfig, SmartSdrDevice, SoapyConfig,
    SoapyDeviceInfo, SoundCardChannel, SoundCardConfig, SoundFormat, SpyServerConfig,
    SpyServerFormat, StopBits, TRUSDX_RX_RATE_HZ, TRUSDX_TX_RATE_HZ, TciConfig, TrUsdxAudio,
    Transverter, cat_iq_offset_max_hz, converter_preset_name, diversity_cost_note, elad_cat_baud,
    format_freq_ranges, hackrf_serial_matches, hpsdr_alex_oc, hpsdr_n2adr_oc, parse_freq_ranges,
};
pub use rds::{
    RdsClock, RdsData, RdsGroupLog, RdsStandard, RdsStats, RtPlus, af_code_hz, pi_callsign,
    pty_name, rt_plus_class,
};
pub use region::{Region, region, set_region};
pub use relay::{
    DEFAULT_HOLD_MS, DEFAULT_LEAD_MS, FailSafe, MAX_CHANNEL, RelayBandRow, RelayChannel,
    RelayConfig, RelayDevice, RelayFamily, RelayLink, RelayRole, RelayStatus, SenseConfig,
    SenseLine,
};
pub use repeater::{
    BURST_MS_RANGE, DCS_CODES, MAX_OFFSET_HZ, RepeaterState, Shift, TONE_BURST_HZ, ToneMode,
    TxSubTone, dcs_bits, standard_shift, standard_shift_in,
};
pub use rifp::{
    RIFP_CALLING_HZ, RIFP_MAP_MAX_CHUNKS, RifpEncoding, RifpMeta, RifpProfile, RifpSession,
    RifpSize, RifpStatus,
};
pub use rigctld::RigctldConfig;
pub use rotator::{RotatorConfig, RotatorProtocol};
pub use rsid::{rsid_apply, rsid_name, rsid_names};
pub use satcfg::{
    CELESTRAK_GROUPS, CelestrakGroup, CustomTle, OrbitRings, Passband, SatConfig, SatFreqs,
    SatLink, TleSubStatus, TleSubscription, fmt_mhz as fmt_sat_mhz, parse_tle_block,
};
pub use satlock::{
    C_KM_S, SatLockConfig, SatPass, SatTrackStatus, SatUplink, doppler_rx_hz, doppler_tx_hz,
};
pub use scanner::{
    PANO_FRAMES_DEFAULT, PANO_FRAMES_RANGE, PANO_SETTLE_DEFAULT_MS, PANO_SETTLE_RANGE_MS,
    SCAN_STEPS_HZ, ScanKind, ScanResume, ScanState, ScannerConfig, pano_floor_spread_db,
};
pub use skimmer::{
    CW_SLOT_CHOICES, CW_SLOTS_DEFAULT, CwEngine, SMALL_MACHINE_CORES, SkimmerKind, SkimmerSettings,
    SkimmerSpot,
};
pub use sonde::{
    SONDE_BAND_HZ, SONDE_DEFAULT_HZ, SONDE_MAX_TRACKS, SONDE_TRACK_DEPTH, SondePoint,
    SondeSettings, SondeStatus, SondeTrack, window_reaches_band as sonde_window_reaches_band,
};
pub use spectrum::{
    DEFAULT_DISPLAY_BINS, DEFAULT_ROWS_PER_SEC, MAX_DISPLAY_BINS, MAX_ROWS_PER_SEC, SpectrumConfig,
    SpectrumFrame, reassign_floor_db_default,
};
pub use speech::{
    CallsignStyle, CategoryFlags, DecodeSpeech, FreqStyle, SpeechSettings, TextSpeech, TuneSpeech,
    Verbosity,
};
pub use spot::{Spot, SpotKind, TCI_SPOT_LIFETIME_SECS};
pub use sstv::{SstvMode, SstvStatus};
pub use state::{
    AtuCommandError, AtuState, AtuStatus, CESSB_MAX_DB, CwPeak, FM_DECRACKLE_DEFAULT_DIP,
    FM_DECRACKLE_DIP_RANGE, MAX_DECIMATION, MAX_MANUAL_GAIN_DB, MIN_DECIMATED_RATE_HZ, OffsetState,
    RadioState, RxId, RxState, SAM_MRC_DEFAULT_TAU_S, SAM_MRC_TAU_CHOICES_S,
    SK_FILTER_BOOST_RANGE_DB, SK_FILTER_CLOSE_RANGE_S, SK_FILTER_DEFAULT_AFTER_NR,
    SK_FILTER_DEFAULT_BOOST_DB, SK_FILTER_DEFAULT_CLOSE_S, SK_FILTER_DEFAULT_OPEN_S,
    SK_FILTER_DEFAULT_TAU_S, SK_FILTER_DEFAULT_WIDTH, SK_FILTER_MAX_WIDTH, SK_FILTER_OPEN_RANGE_S,
    SK_FILTER_TAU_RANGE_S, SQUELCH_CLOSED_DB, SQUELCH_OPEN_DB, SWR_LIMIT_MAX, SWR_LIMIT_MIN,
    SWR_TUNE_LIMIT_SCALE, SamSideband, TxState, Vfo, ZOOM_LANE_MARGIN, max_decimation,
    panadapter_fft_ceiling, sam_mrc_tau_snap, swr_tune_limit, zoom_lane_decimation,
};
pub use station::StationConfig;
pub use tciserver::TciServerConfig;
pub use tnc::{TNC_TRANSCRIPT_MAX, TncBw, TncHolder, TncLine, TncLineKind, TncStatus};
pub use tone::{CTCSS_TONES, SubTone};
pub use tx_voice::{
    TX_VOICE_TEST_MAX_S, TxCompState, TxDeEssState, TxEqBand, TxEqEdge, TxEqState, TxGateState,
    TxOutputState, TxVoiceLive, TxVoiceMeters, TxVoiceProfile, TxVoiceStage, TxVoiceState,
    TxVoiceTest,
};
pub use ui::{
    AmpDocked, BandplanKind, ChromeStyle, DetachableModule, DetachedState, DetachedWindow,
    FontSize, LayoutMode, RADIO_OFF_NOTICE, RX_RANGE_BACK_TO, RX_RANGE_REFUSAL, SmeterStyle,
    Solar3dWindow, SpectrumDetail, Speed, TOOLTIP_DELAY_DEFAULT_S, TOOLTIP_DELAY_RANGE_S,
    TOOLTIP_GRACE_DEFAULT_S, TOOLTIP_GRACE_RANGE_S, UiLanguage, UiSettings, UiTheme, WORKSPACE_MAX,
    Workspace, is_rx_range_refusal, notice_to_show,
};
pub use vdl2::{
    VDL2_ALL_CHANNELS, VDL2_CHANNEL_LABELS, VDL2_CHANNEL_SPACING_HZ, VDL2_CHANNELS_HZ, VDL2_CSC_HZ,
    VDL2_DROP_LIST_S, VDL2_GOOD_SPS, VDL2_MESSAGE_MAX, VDL2_MESSAGES, VDL2_MIN_RATE_HZ,
    VDL2_PLAN_CENTER_HZ, VDL2_PLAN_RATE_HZ, VDL2_STATION_MAX, VDL2_STATIONS, VDL2_SYMBOL_RATE,
    VDL2_THRESHOLD_DB, Vdl2Acars, Vdl2AddrKind, Vdl2ChannelStatus, Vdl2Frame, Vdl2Message,
    Vdl2Payload, Vdl2Settings, Vdl2Station, Vdl2Status, Vdl2Xid,
};
pub use voice::{VOICE_MAX_LEN_S, VOICE_SLOTS, VoiceSlotInfo, VoiceStatus, slot_label};
pub use wavelog::{
    WavelogBatch, WavelogConfig, WavelogMerge, WavelogProbe, WavelogResync, WavelogStation,
    WavelogSyncState, apply_resync, fingerprint_display, merge_from_wavelog, plan_resync,
    same_contact,
};
pub use wefax::{
    WEFAX_STATIONS, WefaxChartMeta, WefaxIoc, WefaxLpm, WefaxStation, WefaxStatus, shift_fax_rows,
};
pub use winlink::{
    DEFAULT_CMS_ADDRESS, MAIL_PAGE_MAX, MailAttachment, MailDraft, MailEntry, MailFolder,
    MailListing, MailMessage, WinlinkConfig, WinlinkGateway, WinlinkLane, WinlinkStatus,
};
pub use wsjtx::{CwTextConfig, Map65Config, N1mmConfig, WsjtxConfig};
pub use wspr::{
    BURST_S as WSPR_BURST_S, DEFAULT_TX_HZ as WSPR_DEFAULT_TX_HZ, POWERS_DBM as WSPR_POWERS_DBM,
    POWERS_W as WSPR_POWERS_W, SLOT_S as WSPR_SLOT_S, TX_OFFSET_S as WSPR_TX_OFFSET_S,
    WINDOW_HI_HZ as WSPR_WINDOW_HI_HZ, WINDOW_LO_HZ as WSPR_WINDOW_LO_HZ, WsprSpot, WsprStatus,
    dbm_to_mw, grid4 as wspr_grid4, power_dbm_for_watts, power_label, round_power_dbm,
};
pub use wxsat::{
    WXSAT_BAND_HZ, WXSAT_DEFAULT_HZ, WXSAT_LINE_PIXELS, WXSAT_LRPT_DEFAULT_HZ, WXSAT_LRPT_MAX_ROWS,
    WXSAT_LRPT_ROW_LINES, WXSAT_LRPT_WIDTH, WXSAT_MAX_NEW_LINES, WXSAT_MAX_NEW_ROWS,
    WXSAT_PICTURE_MAX_LINES, WxsatKind, WxsatPicture, WxsatRow, WxsatSettings, WxsatStatus,
    window_covers as wxsat_window_covers,
};
