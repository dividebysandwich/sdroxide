//! A port of the `Client` class in `client.py` — the NET station protocol logic.
//!
//! The model matches `client.py` exactly: a SINGLE `receive_loop` reads;
//! `send_frame` writes behind a `tx` lock ("PTT"); EVERY send triggered by an
//! incoming frame is started in the background with `tokio::spawn` — it is
//! NEVER `await`ed on the `receive_loop` call chain (CLAUDE.md bug #1:
//! deadlock).
//!
//! Other fixes preserved:
//!   - The control window: a `control_window_pause` pause every
//!     `control_window_every` blocks in `_send_blocks` (CLAUDE.md bug #3).
//!   - Rejoin: never declare yourself master if an active beacon is heard
//!     (`reconnect` only sends a `JOIN_REQUEST`).
//!   - Master conflict: the alphabetically smaller callsign wins.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

use rand::Rng;
use tokio::sync::{Notify, broadcast, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};

use crate::channel::{Connector, LinkRx, LinkTx};
use crate::modem::Modem;
use crate::netproto::{
    BLOCK_SIZE, ClientMsg, Frame, MAX_BULK_BLOCKS, MAX_BULK_BYTES, Mode, ServerMsg,
};

use super::types::*;

fn jitter() -> f64 {
    rand::thread_rng().gen_range(0.05f64..0.3)
}

fn new_transfer_id() -> String {
    format!("{:08x}", rand::random::<u32>())
}

/// The name a received file is saved under, inside the received directory.
///
/// Both halves come from the sending station — off the air, or from whoever is
/// on the other end of the network link — and nothing about either can be
/// trusted to be a plain name. Joined raw, a transfer id of `../../autostart/x`
/// or an absolute path put the file wherever the sender liked. So each half is
/// cut down to letters, digits, `-`, `_` and `.`, may not start with a dot,
/// and is capped in length; what is left can only name a file in the one
/// directory it is joined to.
///
/// The caps are in bytes, not characters: a name of 120 four-byte letters
/// would pass a character cap and then fail the file system's 255-byte limit.
/// 16 + 1 + 200 also leaves room for the `_N` that [`save_new_file`] adds.
fn received_file_name(transfer_id: &str, filename: &str) -> String {
    format!(
        "{}_{}",
        plain_name_part(transfer_id, "transfer", 16),
        plain_name_part(filename, "file", 200)
    )
}

fn plain_name_part(raw: &str, fallback: &str, max_bytes: usize) -> String {
    let mut cleaned = String::new();
    for c in raw
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
    {
        if cleaned.len() + c.len_utf8() > max_bytes {
            break;
        }
        cleaned.push(c);
    }
    let cleaned = cleaned.trim_start_matches('.');
    if cleaned.is_empty() { fallback.to_string() } else { cleaned.to_string() }
}

// What a station will hold for other stations' files. Nothing authenticates
// a sender and a BULK_META costs a few bytes, so without these anyone could
// announce transfers until memory ran out, or send files until the disk did.

/// Unfinished incoming transfers held at once.
const MAX_OPEN_INCOMING: usize = 8;
/// Blocks those may announce between them: four full-size transfers.
const MAX_OPEN_INCOMING_BLOCKS: usize = 4 * MAX_BULK_BLOCKS;
/// An unfinished transfer nothing has arrived for in this long is dropped.
/// Long, because a sender that drops off resumes when it comes back.
const INCOMING_IDLE_LIMIT: Duration = Duration::from_secs(60 * 60);
/// Finished incoming transfers kept for the transfer list. Their blocks are
/// gone by then; this bounds the names and ids.
const MAX_FINISHED_INCOMING: usize = 64;
/// The receive folder takes no new file once it holds this much.
const RECEIVED_DIR_BUDGET: u64 = 1 << 30;

/// Drops unfinished transfers idle past [`INCOMING_IDLE_LIMIT`] and the
/// oldest finished ones past [`MAX_FINISHED_INCOMING`]. Returns the
/// `(id, sender)` of each unfinished one dropped, for the log.
fn prune_incoming(
    transfers: &mut BTreeMap<String, TransferIn>,
    now: Instant,
) -> Vec<(String, String)> {
    let mut expired = Vec::new();
    transfers.retain(|id, t| {
        let keep = t.complete || now.saturating_duration_since(t.last_heard) < INCOMING_IDLE_LIMIT;
        if !keep {
            expired.push((id.clone(), t.src.clone()));
        }
        keep
    });
    let mut finished: Vec<(Instant, String)> = transfers
        .values()
        .filter(|t| t.complete)
        .map(|t| (t.last_heard, t.transfer_id.clone()))
        .collect();
    if finished.len() > MAX_FINISHED_INCOMING {
        finished.sort();
        for (_, id) in &finished[..finished.len() - MAX_FINISHED_INCOMING] {
            transfers.remove(id);
        }
    }
    expired
}

/// Why a new incoming transfer of `total_blocks` cannot be taken on beside
/// the unfinished ones in `transfers`, if it cannot. `replacing` is an id
/// the new one replaces, not counted.
fn no_room_for(
    transfers: &BTreeMap<String, TransferIn>,
    replacing: &str,
    total_blocks: usize,
) -> Option<String> {
    let open: Vec<&TransferIn> =
        transfers.values().filter(|t| !t.complete && t.transfer_id != replacing).collect();
    let blocks: usize = open.iter().map(|t| t.total_blocks).sum();
    if open.len() >= MAX_OPEN_INCOMING {
        Some(format!("{MAX_OPEN_INCOMING} transfers are already coming in"))
    } else if blocks + total_blocks > MAX_OPEN_INCOMING_BLOCKS {
        Some(format!(
            "the transfers already coming in hold {blocks} of the {MAX_OPEN_INCOMING_BLOCKS} \
             blocks this station keeps for them"
        ))
    } else {
        None
    }
}

/// The bytes in the files directly inside `dir`. Symlinks count as
/// themselves, not as what they point at.
fn dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok()?.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

/// The bytes already in `dir`, if `incoming` more would take it past `budget`.
fn over_budget(dir: &Path, incoming: u64, budget: u64) -> Option<u64> {
    let used = dir_bytes(dir);
    (used.saturating_add(incoming) > budget).then_some(used)
}

/// How many numbered names [`save_new_file`] tries before it gives up.
const MAX_NAME_TRIES: usize = 1000;

/// Writes `data` to a new file called `name` in `dir`, or `name_2`, `name_3`…
/// when that is taken, and returns where it went.
///
/// It never writes over a file that is already there. The transfer id in the
/// name comes from the sender, so a sender could otherwise send `1a2b3c4d` +
/// `qsl-card.jpg` again and quietly replace a file another station sent.
/// `create_new` is also an exclusive create, so it does not follow a symlink
/// that happens to sit at the name either.
fn save_new_file(dir: &Path, name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::{ErrorKind, Write};
    for n in 1..=MAX_NAME_TRIES {
        let path = dir.join(if n == 1 { name.to_string() } else { numbered_name(name, n) });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(data) {
                    drop(f);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        format!("{name} and {MAX_NAME_TRIES} numbered variants of it are all taken"),
    ))
}

/// `name` with `_n` before its extension, so `x.jpg` stays an image: `x_2.jpg`.
fn numbered_name(name: &str, n: usize) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem}_{n}.{ext}"),
        _ => format!("{name}_{n}"),
    }
}

struct StationState {
    role: Role,
    master: Option<String>,
    backup: Option<String>,
    last_beacon_time: Instant,
    roster: BTreeMap<String, RosterEntry>,
    transfers_in: BTreeMap<String, TransferIn>,
    transfers_out: BTreeMap<String, TransferOut>,
}

pub struct StationShared<C: Connector> {
    callsign: String,
    default_mode: Mode,
    cfg: StationConfig,
    connector: C,
    modem: Modem,

    /// "PTT": only one frame is written at a time. `None` -> the link is down.
    tx: tokio::sync::Mutex<Option<C::Tx>>,
    connected: AtomicBool,
    /// The TX_GRANTED / CHANNEL_BUSY reply `send_frame` is waiting for arrives here.
    tx_reply: Mutex<Option<oneshot::Sender<ServerMsg>>>,
    /// The BULK_STATUS an active ARQ loop is waiting for.
    status_waiters: Mutex<HashMap<String, oneshot::Sender<Vec<usize>>>>,

    state: Mutex<StationState>,
    events: broadcast::Sender<StationEvent>,

    /// `receive_loop` takes its next `rx` from here (drop/reconnect).
    rx_slot: tokio::sync::Mutex<Option<C::Rx>>,
    reconnect_notify: Notify,
    /// Bumped at the start of every [`reconnect`](Self::reconnect). `receive_loop`
    /// reads it when it picks up an `rx` and again if that `rx` closes: a close
    /// with the count unchanged is a real drop and marks the link down; a close
    /// after the count moved is just this reconnect swapping the channel, and
    /// must not touch `connected` — the reconnect has already set it true.
    reconnect_epoch: AtomicU64,
    /// Held for the duration of a [`reconnect`](Self::reconnect) so a double
    /// click on REJOIN cannot run two of them into each other.
    reconnecting: AtomicBool,
}

impl<C: Connector> StationShared<C> {
    fn log(&self, msg: impl Into<String>) {
        let m = msg.into();
        tracing::debug!(callsign = %self.callsign, "{m}");
        let _ = self.events.send(StationEvent::Log(format!("[{}] {m}", self.callsign)));
    }

    fn role(&self) -> Role {
        self.state.lock().unwrap().role
    }

    // ------------------------------------------------------------------ //
    // Low-level send (LBT + backoff)
    // ------------------------------------------------------------------ //
    async fn send_frame(&self, frame: Frame, mode: Mode) -> bool {
        let kind = frame.kind();
        if !self.connected.load(Relaxed) {
            self.log(format!(">> {kind}: not sent — link is down"));
            return false;
        }
        let payload = frame.to_json_bytes();
        let samples = self.modem.modulate(&payload, mode);
        let audio_b64 = crate::channel::samples_to_b64(&samples);
        self.log(format!(
            ">> {kind}: {} payload bytes, {} modem samples ({mode:?}) — asking to transmit",
            payload.len(),
            samples.len()
        ));

        let mut backoff = 0.2_f64;
        for attempt in 0..40 {
            if !self.connected.load(Relaxed) {
                self.log(format!(">> {kind}: giving up — link went down mid-send"));
                return false;
            }
            let reply = {
                let mut tx_guard = self.tx.lock().await;
                let Some(tx) = tx_guard.as_mut() else {
                    self.log(format!(">> {kind}: no transmit link — not sent"));
                    return false;
                };
                let (rtx, rrx) = oneshot::channel();
                *self.tx_reply.lock().unwrap() = Some(rtx);
                if tx.send(ClientMsg::TransmitAudio { audio_b64: audio_b64.clone() }).await.is_err()
                {
                    self.connected.store(false, Relaxed);
                    self.log(format!("!! {kind}: send failed, the link is treated as down"));
                    return false;
                }
                match tokio::time::timeout(Duration::from_secs(8), rrx).await {
                    Ok(Ok(m)) => m,
                    _ => {
                        self.connected.store(false, Relaxed);
                        self.log(format!(
                            "!! {kind}: no transmit-grant reply in 8 s, the link is treated as down"
                        ));
                        return false;
                    }
                }
            }; // the tx lock is released here

            match reply {
                ServerMsg::TxGranted { duration } => {
                    self.log(format!(
                        ">> {kind}: on the air ({:.0} ms), attempt {}",
                        duration * 1000.0,
                        attempt + 1
                    ));
                    tokio::time::sleep(Duration::from_secs_f64(duration)).await;
                    return true;
                }
                ServerMsg::ChannelBusy { retry_after } => {
                    self.log(format!(
                        ">> {kind}: channel busy (attempt {}/40), waiting {retry_after:.2}s",
                        attempt + 1
                    ));
                    tokio::time::sleep(Duration::from_secs_f64(retry_after + jitter())).await;
                    backoff = (backoff * 1.7).min(3.0);
                    let _ = backoff;
                }
                ServerMsg::RxAudio { .. } => {}
            }
        }
        self.log(format!("!! {kind}: channel stayed busy for 40 tries — the send was given up"));
        false
    }

    // ------------------------------------------------------------------ //
    // Receive loop (the SINGLE reader)
    // ------------------------------------------------------------------ //
    async fn receive_loop(self: Arc<Self>) {
        'outer: loop {
            // The reconnect count as of the moment we pick up this rx — see the
            // `None` arm below.
            let epoch = self.reconnect_epoch.load(Relaxed);
            // IMPORTANT: do NOT hold the rx_slot lock across `.await` —
            // otherwise `reconnect` cannot put the new rx in and `notified()`
            // never completes (deadlock). The lock is held only for the
            // duration of `take()`.
            let maybe_rx = self.rx_slot.lock().await.take();
            let mut rx = match maybe_rx {
                Some(rx) => rx,
                None => {
                    self.reconnect_notify.notified().await;
                    continue 'outer;
                }
            };
            loop {
                match rx.recv().await {
                    None => {
                        // A close with the reconnect count unchanged is a real
                        // drop and marks the link down. A close after a
                        // reconnect bumped the count is just that reconnect
                        // swapping the channel under us — `connected` has
                        // already been set true and must be left alone, or the
                        // rejoined station's first JOIN sees a dead link.
                        if self.reconnect_epoch.load(Relaxed) == epoch {
                            self.connected.store(false, Relaxed);
                        }
                        continue 'outer;
                    }
                    Some(msg) => match msg {
                        ServerMsg::TxGranted { .. } | ServerMsg::ChannelBusy { .. } => {
                            if let Some(s) = self.tx_reply.lock().unwrap().take() {
                                let _ = s.send(msg);
                            }
                        }
                        ServerMsg::RxAudio { audio_b64 } => {
                            let Ok(samples) = crate::channel::b64_to_samples(&audio_b64) else {
                                continue;
                            };
                            let Some(payload) = self.modem.demodulate(&samples) else {
                                continue; // could not decode -> treated as "not heard"
                            };
                            let Ok(frame) = serde_json::from_slice::<Frame>(&payload) else {
                                continue;
                            };
                            self.handle_frame(frame).await;
                        }
                    },
                }
            }
        }
    }

    async fn handle_frame(self: &Arc<Self>, frame: Frame) {
        let src = frame.src().map(|s| s.to_string());
        let dst = frame.dst().to_string();
        let is_self = src.as_deref() == Some(self.callsign.as_str());
        let for_me = dst == "ALL" || dst == self.callsign;

        if !matches!(frame, Frame::BulkBlock { .. }) {
            self.log(format!(
                "<< {} from {} -> {dst}{}",
                frame.kind(),
                src.as_deref().unwrap_or("?"),
                if is_self { " (our own transmit, heard back)" } else { "" }
            ));
        }

        if !is_self && let Some(s) = &src {
            self.touch_roster(s);
        }

        match &frame {
            Frame::Beacon { .. } => self.on_beacon(&frame).await,

            Frame::JoinRequest { .. } if !is_self => {
                let src = src.clone().unwrap_or_default();
                if self.role() == Role::Master {
                    self.log(format!("{src} joined the net"));
                }
                self.request_missing_from(&src);
            }

            Frame::Chat { text, .. } if !is_self && for_me => {
                let scope = if dst == "ALL" { ChatScope::Broadcast } else { ChatScope::Private };
                let _ = self.events.send(StationEvent::Chat {
                    from: src.clone().unwrap_or_default(),
                    scope,
                    text: text.clone(),
                });
            }

            Frame::BulkMeta { .. } if !is_self && for_me => self.on_bulk_meta(&frame),
            Frame::BulkBlock { .. } if for_me => self.on_bulk_block(&frame),

            Frame::BulkEnd { .. } if for_me => {
                let this = Arc::clone(self);
                let f = frame.clone();
                tokio::spawn(async move { this.on_bulk_end(f).await });
            }
            Frame::BulkStatus { .. } if dst == self.callsign => {
                let this = Arc::clone(self);
                let f = frame.clone();
                tokio::spawn(async move { this.on_bulk_status(f).await });
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ //
    // Roster
    // ------------------------------------------------------------------ //
    fn touch_roster(self: &Arc<Self>, callsign: &str) {
        let was_lost = {
            let mut st = self.state.lock().unwrap();
            let was_lost =
                st.roster.get(callsign).map(|e| e.status == RosterStatus::Lost).unwrap_or(false);
            st.roster.insert(
                callsign.to_string(),
                RosterEntry { last_seen: Instant::now(), status: RosterStatus::Active },
            );
            was_lost
        };
        let _ = self.events.send(StationEvent::StateChanged);
        if was_lost {
            self.log(format!("{callsign} became visible again"));
            self.request_missing_from(callsign);
        }
    }

    fn age_roster(&self) {
        let now = Instant::now();
        let mut newly_lost = Vec::new();
        let mut changed = false;
        {
            let mut st = self.state.lock().unwrap();
            let remove_to = self.cfg.remove_timeout;
            let lost_to = self.cfg.lost_timeout;
            let before = st.roster.len();
            st.roster.retain(|_, info| now.duration_since(info.last_seen) <= remove_to);
            if st.roster.len() != before {
                changed = true;
            }
            for (c, info) in st.roster.iter_mut() {
                if now.duration_since(info.last_seen) > lost_to && info.status != RosterStatus::Lost
                {
                    info.status = RosterStatus::Lost;
                    newly_lost.push(c.clone());
                    changed = true;
                }
            }
        }
        for c in newly_lost {
            self.log(format!("{c} marked as lost"));
        }
        if changed {
            let _ = self.events.send(StationEvent::StateChanged);
        }
    }

    /// When a station comes back, request the missing blocks for the
    /// half-finished transfers received from it (SPAWN — CLAUDE.md #1).
    fn request_missing_from(self: &Arc<Self>, src: &str) {
        let reqs: Vec<(String, Vec<usize>)> = {
            let st = self.state.lock().unwrap();
            st.transfers_in
                .values()
                .filter(|t| t.src == src && !t.complete)
                .filter_map(|t| {
                    let m = t.missing_blocks();
                    (!m.is_empty()).then(|| (t.transfer_id.clone(), m))
                })
                .collect()
        };
        for (tid, missing) in reqs {
            self.log(format!(
                "[{tid}] {src} came back, requesting {} missing blocks",
                missing.len()
            ));
            let this = Arc::clone(self);
            let src = src.to_string();
            let mode = self.default_mode;
            tokio::spawn(async move {
                this.send_frame(
                    Frame::BulkStatus {
                        src: this.callsign.clone(),
                        dst: src,
                        transfer_id: tid,
                        missing,
                    },
                    mode,
                )
                .await;
            });
        }
    }

    // ------------------------------------------------------------------ //
    // Master election / beacon / failover
    // ------------------------------------------------------------------ //
    async fn on_beacon(&self, frame: &Frame) {
        let Frame::Beacon { src, backup, roster, .. } = frame else {
            return;
        };
        let now = Instant::now();
        let mut conflict = false;
        let mut role_evt: Option<Role> = None;
        {
            let mut st = self.state.lock().unwrap();

            if st.role == Role::Master && *src != self.callsign {
                if src.as_str() < self.callsign.as_str() {
                    conflict = true;
                    st.role = Role::Listener;
                    role_evt = Some(Role::Listener);
                } else {
                    return;
                }
            }

            st.last_beacon_time = now;
            st.master = Some(src.clone());
            st.backup = backup.clone();
            for c in roster {
                if c != &self.callsign {
                    let e = st
                        .roster
                        .entry(c.clone())
                        .or_insert(RosterEntry { last_seen: now, status: RosterStatus::Active });
                    e.last_seen = now;
                    e.status = RosterStatus::Active;
                }
            }
            if st.role != Role::Master {
                let r = if st.backup.as_deref() == Some(self.callsign.as_str()) {
                    Role::Backup
                } else {
                    Role::Listener
                };
                if r != st.role {
                    role_evt = Some(r);
                }
                st.role = r;
            }
        }

        if conflict {
            self.log(format!("master conflict: {src} continues, I am backing off"));
        }
        if let Some(r) = role_evt {
            let _ = self.events.send(StationEvent::RoleChanged(r));
        }
        let _ = self.events.send(StationEvent::StateChanged);
    }

    async fn master_watchdog(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if !self.connected.load(Relaxed) {
                continue;
            }
            self.age_roster();
            let now = Instant::now();
            let take_over = {
                let st = self.state.lock().unwrap();
                st.role != Role::Master
                    && now.duration_since(st.last_beacon_time) > self.cfg.beacon_timeout
                    && (st.role == Role::Backup || st.master.is_none())
            };
            if take_over {
                {
                    let mut st = self.state.lock().unwrap();
                    st.role = Role::Master;
                    st.last_beacon_time = now;
                }
                self.log("beacon timed out -> taking the master role");
                let _ = self.events.send(StationEvent::RoleChanged(Role::Master));
                self.send_beacon().await;
            }
        }
    }

    async fn beacon_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(self.cfg.beacon_interval).await;
            if self.role() == Role::Master && self.connected.load(Relaxed) {
                self.send_beacon().await;
            }
        }
    }

    fn pick_backup(&self) -> Option<String> {
        let st = self.state.lock().unwrap();
        st.roster
            .iter()
            .filter(|(c, e)| e.status == RosterStatus::Active && c.as_str() != self.callsign)
            .map(|(c, _)| c.clone())
            .min()
    }

    async fn send_beacon(&self) {
        let backup = self.pick_backup();
        let roster_list: Vec<String> = {
            let mut st = self.state.lock().unwrap();
            st.backup = backup.clone();
            let mut v = vec![self.callsign.clone()];
            v.extend(st.roster.keys().cloned());
            v
        };
        self.send_frame(
            Frame::Beacon {
                src: self.callsign.clone(),
                dst: "ALL".into(),
                backup,
                roster: roster_list,
            },
            Mode::Bpsk,
        )
        .await;
    }

    // ------------------------------------------------------------------ //
    // Chat
    // ------------------------------------------------------------------ //
    async fn chat(&self, text: &str, dst: &str) -> bool {
        self.send_frame(
            Frame::Chat {
                src: self.callsign.clone(),
                dst: dst.to_string(),
                text: text.to_string(),
            },
            Mode::Bpsk,
        )
        .await
    }

    // ------------------------------------------------------------------ //
    // Bulk transfer - send
    // ------------------------------------------------------------------ //
    async fn send_bulk(self: Arc<Self>, path: PathBuf, dst: String) {
        let data = match std::fs::read(&path) {
            Ok(d) => d,
            Err(_) => {
                self.log(format!("file not found: {}", path.display()));
                return;
            }
        };
        if data.len() > MAX_BULK_BYTES {
            self.log(format!(
                "{} is too large to send: {} bytes, and a transfer carries at most {MAX_BULK_BYTES}",
                path.display(),
                data.len()
            ));
            return;
        }
        let n_blocks = data.len().div_ceil(BLOCK_SIZE).max(1);
        let mut blocks = BTreeMap::new();
        for i in 0..n_blocks {
            let s = i * BLOCK_SIZE;
            let e = (s + BLOCK_SIZE).min(data.len());
            blocks.insert(i, data[s..e].to_vec());
        }
        let transfer_id = new_transfer_id();
        let filename = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
        let mode = self.default_mode;
        {
            let mut st = self.state.lock().unwrap();
            st.transfers_out.insert(
                transfer_id.clone(),
                TransferOut {
                    transfer_id: transfer_id.clone(),
                    filename: filename.clone(),
                    dst: dst.clone(),
                    blocks,
                    mode,
                    arq_round: 0,
                    sent: 0,
                    done: false,
                },
            );
        }
        self.log(format!(
            "[{transfer_id}] {filename} -> {dst} starting ({} B, {n_blocks} blocks, {})",
            data.len(),
            mode.as_str()
        ));
        let _ = self.events.send(StationEvent::StateChanged);

        if !self
            .send_frame(
                Frame::BulkMeta {
                    src: self.callsign.clone(),
                    dst: dst.clone(),
                    transfer_id: transfer_id.clone(),
                    filename: filename.clone(),
                    total_blocks: n_blocks,
                    total_size: data.len(),
                },
                mode,
            )
            .await
        {
            self.log(format!("[{transfer_id}] could not start (no link)"));
            return;
        }

        let all: Vec<usize> = (0..n_blocks).collect();
        if !self.send_blocks(&transfer_id, &all).await {
            self.log(format!("[{transfer_id}] the link dropped, the transfer is suspended"));
            return;
        }
        if !self
            .send_frame(
                Frame::BulkEnd {
                    src: self.callsign.clone(),
                    dst: dst.clone(),
                    transfer_id: transfer_id.clone(),
                },
                mode,
            )
            .await
        {
            return;
        }

        for round_no in 0..6 {
            let missing = self.wait_for_status(&transfer_id, Duration::from_secs(6)).await;
            if !self.connected.load(Relaxed) {
                self.log(format!("[{transfer_id}] the link dropped, the transfer is suspended"));
                return;
            }
            let Some(missing) = missing else {
                self.log(format!("[{transfer_id}] no status reply (round {})", round_no + 1));
                continue;
            };
            if missing.is_empty() {
                self.log(format!("[{transfer_id}] complete (round {})", round_no + 1));
                self.mark_out_done(&transfer_id);
                return;
            }
            self.log(format!(
                "[{transfer_id}] resending {} blocks (round {})",
                missing.len(),
                round_no + 1
            ));
            if let Some(t) = self.state.lock().unwrap().transfers_out.get_mut(&transfer_id) {
                t.arq_round = round_no + 1;
            }
            if !self.send_blocks(&transfer_id, &missing).await {
                return;
            }
            self.send_frame(
                Frame::BulkEnd {
                    src: self.callsign.clone(),
                    dst: dst.clone(),
                    transfer_id: transfer_id.clone(),
                },
                mode,
            )
            .await;
        }
        self.log(format!(
            "[{transfer_id}] reached the round limit; it will resume automatically if the receiver comes back"
        ));
    }

    async fn send_blocks(&self, transfer_id: &str, seqs: &[usize]) -> bool {
        let (dst, mode) = {
            let st = self.state.lock().unwrap();
            let Some(t) = st.transfers_out.get(transfer_id) else {
                return false;
            };
            (t.dst.clone(), t.mode)
        };
        for (i, &seq) in seqs.iter().enumerate() {
            if !self.connected.load(Relaxed) {
                return false;
            }
            let data = {
                let st = self.state.lock().unwrap();
                match st.transfers_out.get(transfer_id).and_then(|t| t.blocks.get(&seq)) {
                    Some(d) => d.clone(),
                    None => return false,
                }
            };
            let crc = crate::netproto::crc32(&data);
            let ok = self
                .send_frame(
                    Frame::BulkBlock {
                        src: self.callsign.clone(),
                        dst: dst.clone(),
                        transfer_id: transfer_id.to_string(),
                        seq,
                        data: crate::netproto::b64e(&data),
                        crc,
                    },
                    mode,
                )
                .await;
            if !ok {
                return false;
            }
            if let Some(t) = self.state.lock().unwrap().transfers_out.get_mut(transfer_id) {
                t.sent += 1;
            }
            let _ = self.events.send(StationEvent::StateChanged);

            // The control window (CLAUDE.md bug #3): a control_window_pause
            // pause every control_window_every blocks — so chat AND BEACONs
            // can get through. The rationale for the values is in CLAUDE.md.
            if (i + 1) % self.cfg.control_window_every == 0 {
                tokio::time::sleep(self.cfg.control_window_pause).await;
            }
        }
        true
    }

    async fn wait_for_status(&self, transfer_id: &str, timeout: Duration) -> Option<Vec<usize>> {
        let (tx, rx) = oneshot::channel();
        self.status_waiters.lock().unwrap().insert(transfer_id.to_string(), tx);
        let res = tokio::time::timeout(timeout, rx).await;
        self.status_waiters.lock().unwrap().remove(transfer_id);
        match res {
            Ok(Ok(missing)) => Some(missing),
            _ => None,
        }
    }

    async fn on_bulk_status(self: &Arc<Self>, frame: Frame) {
        let Frame::BulkStatus { src, transfer_id, missing, .. } = frame else {
            return;
        };

        // Only the station a transfer went to answers for it. Anyone else's
        // "nothing missing" would end the ARQ loop early and its list would
        // make us resend at its bidding. A transfer to ALL has many rightful
        // receivers, so there any of them may answer.
        let addressee = {
            let st = self.state.lock().unwrap();
            st.transfers_out.get(&transfer_id).map(|t| t.dst.clone())
        };
        if let Some(dst) = &addressee
            && dst != "ALL"
            && *dst != src
        {
            self.log(format!(
                "[{transfer_id}] status from {src}, but the transfer went to {dst}; ignored"
            ));
            return;
        }

        if let Some(tx) = self.status_waiters.lock().unwrap().remove(&transfer_id) {
            let _ = tx.send(missing);
            return;
        }

        // No active ARQ loop but we still hold the blocks -> a delayed "carry on".
        if let Some(dst) = addressee
            && !missing.is_empty()
        {
            self.log(format!(
                "[{transfer_id}] delayed resume request: resending {} blocks",
                missing.len()
            ));
            let this = Arc::clone(self);
            let mode = self.default_mode;
            tokio::spawn(async move {
                if this.send_blocks(&transfer_id, &missing).await {
                    this.send_frame(
                        Frame::BulkEnd {
                            src: this.callsign.clone(),
                            dst,
                            transfer_id: transfer_id.clone(),
                        },
                        mode,
                    )
                    .await;
                }
            });
        }
    }

    // ------------------------------------------------------------------ //
    // Bulk transfer - receive
    // ------------------------------------------------------------------ //
    fn on_bulk_meta(&self, frame: &Frame) {
        let Frame::BulkMeta { src, dst, transfer_id, filename, total_blocks, .. } = frame else {
            return;
        };
        if *total_blocks > MAX_BULK_BLOCKS {
            self.log(format!(
                "[{transfer_id}] {src} announced {total_blocks} blocks, more than the \
                 {MAX_BULK_BLOCKS} a transfer may have; ignored"
            ));
            return;
        }
        let (refused, expired) = {
            let mut st = self.state.lock().unwrap();
            let now = Instant::now();
            let expired = prune_incoming(&mut st.transfers_in, now);
            let refused = match st.transfers_in.get_mut(transfer_id) {
                // A transfer belongs to the station that announced it. Another
                // station reusing the id may not take it over, and the sender
                // announcing it again must not throw away the blocks already here.
                Some(t) if t.src != *src => {
                    Some(format!("{src} announced a transfer {} already started", t.src))
                }
                Some(t) if t.filename == *filename && t.total_blocks == *total_blocks => {
                    t.last_heard = now;
                    drop(st);
                    self.log_expired(&expired);
                    return;
                }
                _ => no_room_for(&st.transfers_in, transfer_id, *total_blocks)
                    .map(|why| format!("{src} announced {filename}, but {why}")),
            };
            if refused.is_none() {
                st.transfers_in.insert(
                    transfer_id.clone(),
                    TransferIn {
                        transfer_id: transfer_id.clone(),
                        filename: filename.clone(),
                        total_blocks: *total_blocks,
                        src: src.clone(),
                        dst: dst.clone(),
                        received: BTreeMap::new(),
                        complete: false,
                        saved_path: None,
                        last_heard: now,
                    },
                );
            }
            (refused, expired)
        };
        self.log_expired(&expired);
        if let Some(why) = refused {
            self.log(format!("[{transfer_id}] {why}; ignored"));
            return;
        }
        self.log(format!(
            "[{transfer_id}] {src} started a transfer: {filename} ({total_blocks} blocks)"
        ));
        let _ = self.events.send(StationEvent::StateChanged);
    }

    fn log_expired(&self, expired: &[(String, String)]) {
        for (id, src) in expired {
            self.log(format!(
                "[{id}] nothing from {src} for {} min, the unfinished transfer is dropped",
                INCOMING_IDLE_LIMIT.as_secs() / 60
            ));
        }
        if !expired.is_empty() {
            let _ = self.events.send(StationEvent::StateChanged);
        }
    }

    fn on_bulk_block(&self, frame: &Frame) {
        let Frame::BulkBlock { src, transfer_id, seq, data, crc, .. } = frame else {
            return;
        };
        let Ok(bytes) = crate::netproto::b64d(data) else {
            return;
        };
        if crate::netproto::crc32(&bytes) != *crc {
            return; // CRC mismatch -> ignore it, ARQ will re-request it
        }
        {
            let mut st = self.state.lock().unwrap();
            if let Some(t) = st.transfers_in.get_mut(transfer_id) {
                // Only the station that announced the transfer adds to it.
                if t.src != *src {
                    return;
                }
                // A block past the announced end is not part of the file and
                // would only be kept: nothing ever reads it back out.
                if t.complete || *seq >= t.total_blocks {
                    return;
                }
                t.received.insert(*seq, bytes);
                t.last_heard = Instant::now();
            }
        }
        let _ = self.events.send(StationEvent::StateChanged);
    }

    async fn on_bulk_end(self: &Arc<Self>, frame: Frame) {
        let Frame::BulkEnd { src, transfer_id, .. } = frame else {
            return;
        };
        let (missing, total, complete_already) = {
            let mut st = self.state.lock().unwrap();
            let Some(t) = st.transfers_in.get_mut(&transfer_id) else {
                return;
            };
            // Nor may another station close it, or be sent its status.
            if t.src != src {
                return;
            }
            t.last_heard = Instant::now();
            (t.missing_blocks(), t.total_blocks, t.complete)
        };
        if complete_already {
            return;
        }
        if missing.is_empty() {
            self.save_transfer(&transfer_id);
        } else {
            self.log(format!(
                "[{transfer_id}] {}/{total} blocks missing, requesting them",
                missing.len()
            ));
        }
        // Send BULK_STATUS in EVERY case (SPAWN — CLAUDE.md #1).
        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.send_frame(
                Frame::BulkStatus { src: this.callsign.clone(), dst: src, transfer_id, missing },
                Mode::Bpsk,
            )
            .await;
        });
    }

    fn save_transfer(&self, transfer_id: &str) {
        let (data, filename, src) = {
            let mut st = self.state.lock().unwrap();
            let Some(t) = st.transfers_in.get_mut(transfer_id) else {
                return;
            };
            t.complete = true;
            // Taken, not copied: once the file is saved the blocks are not
            // needed, and kept they would add up with every file received.
            let received = std::mem::take(&mut t.received);
            let mut buf = Vec::new();
            for seq in 0..t.total_blocks {
                if let Some(b) = received.get(&seq) {
                    buf.extend_from_slice(b);
                }
            }
            (buf, t.filename.clone(), t.src.clone())
        };
        let _ = std::fs::create_dir_all(&self.cfg.received_dir);
        if let Some(used) =
            over_budget(&self.cfg.received_dir, data.len() as u64, RECEIVED_DIR_BUDGET)
        {
            const MIB: u64 = 1 << 20;
            self.log(format!(
                "[{transfer_id}] {filename} not saved: {} already holds {} MiB, and {} MiB \
                 more would pass the {} MiB it may hold; delete files there to receive more",
                self.cfg.received_dir.display(),
                used / MIB,
                (data.len() as u64).div_ceil(MIB),
                RECEIVED_DIR_BUDGET / MIB
            ));
            return;
        }
        let name = received_file_name(transfer_id, &filename);
        let out_path = match save_new_file(&self.cfg.received_dir, &name, &data) {
            Ok(p) => p,
            Err(e) => {
                self.log(format!("[{transfer_id}] could not be saved: {e}"));
                return;
            }
        };
        let p = out_path.display().to_string();
        if let Some(t) = self.state.lock().unwrap().transfers_in.get_mut(transfer_id) {
            t.saved_path = Some(p.clone());
        }
        self.log(format!("[{transfer_id}] complete -> {p}"));
        let _ = self.events.send(StationEvent::Transfer {
            id: transfer_id.to_string(),
            dir: TransferDir::In,
            filename,
            peer: src,
            have: 0,
            total: 0,
            done: true,
            saved_path: Some(p),
        });
        let _ = self.events.send(StationEvent::StateChanged);
    }

    fn mark_out_done(&self, transfer_id: &str) {
        if let Some(t) = self.state.lock().unwrap().transfers_out.get_mut(transfer_id) {
            t.done = true;
        }
        let _ = self.events.send(StationEvent::StateChanged);
    }

    // ------------------------------------------------------------------ //
    // Connection management
    // ------------------------------------------------------------------ //
    async fn drop_link(&self) {
        self.connected.store(false, Relaxed);
        if let Some(mut tx) = self.tx.lock().await.take() {
            tx.close();
        }
        self.log(
            "!! link dropped (simulated) - state is preserved, you can come back with /reconnect",
        );
        let _ = self.events.send(StationEvent::StateChanged);
    }

    async fn reconnect(self: &Arc<Self>) {
        if self.connected.load(Relaxed) {
            self.log("already connected");
            return;
        }
        if self.reconnecting.swap(true, Relaxed) {
            self.log("reconnect already in progress — ignoring the repeat");
            return;
        }
        // Every early return from here on must clear `reconnecting`.
        self.reconnect_epoch.fetch_add(1, Relaxed);
        self.log("reconnecting — dialing the channel");
        let (tx, rx) = match self.connector.connect().await {
            Ok(p) => p,
            Err(e) => {
                self.log(format!("!! could not reconnect: {e}"));
                self.reconnecting.store(false, Relaxed);
                return;
            }
        };
        *self.tx.lock().await = Some(tx);
        *self.rx_slot.lock().await = Some(rx);
        self.connected.store(true, Relaxed);
        {
            let mut st = self.state.lock().unwrap();
            st.role = Role::Listener; // rejoin: never declare master if an active beacon is heard
            st.last_beacon_time = Instant::now();
        }
        self.reconnect_notify.notify_one();
        self.reconnecting.store(false, Relaxed);
        self.log("reconnected to the channel");
        let _ = self.events.send(StationEvent::RoleChanged(Role::Listener));

        let this = Arc::clone(self);
        let mode = self.default_mode;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            this.send_frame(
                Frame::JoinRequest { src: this.callsign.clone(), dst: "ALL".into() },
                mode,
            )
            .await;
            this.resume_pending_receives();
        });
    }

    fn resume_pending_receives(self: &Arc<Self>) {
        let reqs: Vec<(String, String, Vec<usize>)> = {
            let st = self.state.lock().unwrap();
            st.transfers_in
                .values()
                .filter(|t| !t.complete)
                .filter_map(|t| {
                    let m = t.missing_blocks();
                    (!m.is_empty()).then(|| (t.transfer_id.clone(), t.src.clone(), m))
                })
                .collect()
        };
        for (tid, src, missing) in reqs {
            self.log(format!(
                "[{tid}] we are back, requesting {} missing blocks from {src}",
                missing.len()
            ));
            let this = Arc::clone(self);
            let mode = self.default_mode;
            tokio::spawn(async move {
                this.send_frame(
                    Frame::BulkStatus {
                        src: this.callsign.clone(),
                        dst: src,
                        transfer_id: tid,
                        missing,
                    },
                    mode,
                )
                .await;
            });
        }
    }

    fn snapshot(&self) -> StationSnapshot {
        let st = self.state.lock().unwrap();
        let now = Instant::now();
        StationSnapshot {
            callsign: self.callsign.clone(),
            role: st.role,
            master: st.master.clone(),
            backup: st.backup.clone(),
            connected: self.connected.load(Relaxed),
            roster: st
                .roster
                .iter()
                .map(|(c, e)| (c.clone(), e.status, now.duration_since(e.last_seen).as_secs_f64()))
                .collect(),
            transfers_in: st
                .transfers_in
                .values()
                .map(|t| TransferSnapshot {
                    id: t.transfer_id.clone(),
                    filename: t.filename.clone(),
                    peer: t.src.clone(),
                    have: if t.complete { t.total_blocks } else { t.received.len() },
                    total: t.total_blocks,
                    complete: t.complete,
                    arq_round: 0,
                })
                .collect(),
            transfers_out: st
                .transfers_out
                .values()
                .map(|t| TransferSnapshot {
                    id: t.transfer_id.clone(),
                    filename: t.filename.clone(),
                    peer: t.dst.clone(),
                    have: t.sent.min(t.blocks.len()),
                    total: t.blocks.len(),
                    complete: t.done,
                    arq_round: t.arq_round,
                })
                .collect(),
        }
    }
}

// ------------------------------------------------------------------ //
// Public handle
// ------------------------------------------------------------------ //

/// A NET station. `start` connects and starts the background tasks; when it is
/// dropped the tasks are aborted.
pub struct Station<C: Connector> {
    shared: Arc<StationShared<C>>,
    tasks: Vec<JoinHandle<()>>,
}

impl<C: Connector> Station<C> {
    pub async fn start(
        connector: C,
        callsign: &str,
        mode: Mode,
        cfg: StationConfig,
    ) -> anyhow::Result<Self> {
        let (tx, rx) = connector.connect().await?;
        let (events, _) = broadcast::channel(512);
        let shared = Arc::new(StationShared {
            callsign: callsign.to_uppercase(),
            default_mode: mode,
            cfg,
            connector,
            modem: Modem::new(),
            tx: tokio::sync::Mutex::new(Some(tx)),
            connected: AtomicBool::new(true),
            tx_reply: Mutex::new(None),
            status_waiters: Mutex::new(HashMap::new()),
            state: Mutex::new(StationState {
                role: Role::Listener,
                master: None,
                backup: None,
                last_beacon_time: Instant::now(),
                roster: BTreeMap::new(),
                transfers_in: BTreeMap::new(),
                transfers_out: BTreeMap::new(),
            }),
            events,
            rx_slot: tokio::sync::Mutex::new(Some(rx)),
            reconnect_notify: Notify::new(),
            reconnect_epoch: AtomicU64::new(0),
            reconnecting: AtomicBool::new(false),
        });
        let _ = std::fs::create_dir_all(&shared.cfg.received_dir);

        shared.log(format!(
            "station started as {} ({:?}); receive/watchdog/beacon tasks up",
            shared.callsign, shared.default_mode
        ));

        let tasks = vec![
            tokio::spawn(StationShared::receive_loop(Arc::clone(&shared))),
            tokio::spawn(StationShared::master_watchdog(Arc::clone(&shared))),
            tokio::spawn(StationShared::beacon_loop(Arc::clone(&shared))),
        ];

        // The first JOIN_REQUEST — a short delay so receive_loop's first turn
        // runs (CLAUDE.md: otherwise the first TX_GRANTED is missed).
        let s = Arc::clone(&shared);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            s.log("joining the net — sending the first JOIN_REQUEST");
            s.send_frame(
                Frame::JoinRequest { src: s.callsign.clone(), dst: "ALL".into() },
                s.default_mode,
            )
            .await;
        });

        Ok(Self { shared, tasks })
    }

    pub fn callsign(&self) -> &str {
        &self.shared.callsign
    }
    pub fn subscribe(&self) -> broadcast::Receiver<StationEvent> {
        self.shared.events.subscribe()
    }
    pub fn snapshot(&self) -> StationSnapshot {
        self.shared.snapshot()
    }
    pub fn role(&self) -> Role {
        self.shared.role()
    }
    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Relaxed)
    }

    pub async fn chat(&self, text: &str, dst: &str) -> bool {
        self.shared.chat(text, dst).await
    }

    /// Send a file/image (runs in the background).
    pub fn send_file(&self, path: impl Into<PathBuf>, dst: &str) {
        let s = Arc::clone(&self.shared);
        let path = path.into();
        let dst = dst.to_string();
        tokio::spawn(async move { s.send_bulk(path, dst).await });
    }

    pub async fn drop_link(&self) {
        self.shared.drop_link().await
    }
    pub async fn reconnect(&self) {
        let s = Arc::clone(&self.shared);
        s.reconnect().await
    }

    // -- fire-and-forget variants (so the GUI command loop is not blocked) --

    pub fn chat_bg(&self, text: &str, dst: &str) {
        let s = Arc::clone(&self.shared);
        let (t, d) = (text.to_string(), dst.to_string());
        tokio::spawn(async move {
            s.chat(&t, &d).await;
        });
    }

    pub fn drop_bg(&self) {
        let s = Arc::clone(&self.shared);
        tokio::spawn(async move { s.drop_link().await });
    }

    pub fn reconnect_bg(&self) {
        let s = Arc::clone(&self.shared);
        tokio::spawn(async move { s.reconnect().await });
    }
}

impl<C: Connector> Drop for Station<C> {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{numbered_name, received_file_name, save_new_file};
    use std::path::{Component, Path};

    /// Whatever a sender puts in the two fields, the result is one plain file
    /// name: joined to the received directory it cannot leave it.
    #[test]
    fn a_received_name_never_leaves_the_received_directory() {
        let hostile = [
            ("../../autostart/evil", "x.desktop"),
            ("/home/v/.config/autostart/evil", "x.desktop"),
            ("1234abcd", "../../../../.bashrc"),
            ("1234abcd", "/etc/passwd"),
            ("..\\..\\Startup\\a", "x.bat"),
            ("1234abcd", "..\\..\\x.bat"),
            ("C:", "x.bat"),
            ("\\\\host\\share", "x"),
            ("", ""),
            ("..", ".."),
            ("1234abcd", "a\0b"),
        ];
        let dir = Path::new("/srv/atchat_received");
        for (id, name) in hostile {
            let file = received_file_name(id, name);
            assert!(!file.starts_with('.'), "{id:?}/{name:?} -> {file:?} is hidden");
            let joined = dir.join(&file);
            assert_eq!(joined.parent(), Some(dir), "{id:?}/{name:?} -> {file:?} escapes");
            assert!(
                Path::new(&file).components().all(|c| matches!(c, Component::Normal(_))),
                "{id:?}/{name:?} -> {file:?} is not a plain name"
            );
            assert!(!file.contains([':', '/', '\\', '\0']), "{id:?}/{name:?} -> {file:?}");
        }
    }

    #[test]
    fn an_ordinary_name_is_kept() {
        assert_eq!(received_file_name("1a2b3c4d", "qsl-card.jpg"), "1a2b3c4d_qsl-card.jpg");
        assert_eq!(received_file_name("1a2b3c4d", "Grüße.txt"), "1a2b3c4d_Grüße.txt");
        assert_eq!(received_file_name("1a2b3c4d", "my file.txt"), "1a2b3c4d_my_file.txt");
    }

    /// Four-byte letters: a character cap would let 200 of them through as
    /// 800 bytes, past the 255 a file name may have.
    #[test]
    fn a_long_name_fits_the_file_system_with_room_for_a_number() {
        let name = received_file_name(&"𝔞".repeat(40), &"𝔟".repeat(300));
        assert!(name.len() <= 16 + 1 + 200, "{} bytes", name.len());
        assert!(numbered_name(&name, super::MAX_NAME_TRIES).len() <= 255);
    }

    #[test]
    fn a_number_goes_before_the_extension() {
        assert_eq!(numbered_name("1a2b_x.jpg", 2), "1a2b_x_2.jpg");
        assert_eq!(numbered_name("1a2b_x.tar.gz", 3), "1a2b_x.tar_3.gz");
        assert_eq!(numbered_name("1a2b_x", 2), "1a2b_x_2");
    }

    /// The same name twice keeps both files, the first one unchanged.
    #[test]
    fn a_second_file_of_the_same_name_does_not_replace_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let a = save_new_file(dir.path(), "1a2b3c4d_qsl.jpg", b"first").unwrap();
        let b = save_new_file(dir.path(), "1a2b3c4d_qsl.jpg", b"second").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"first");
        assert_eq!(std::fs::read(&b).unwrap(), b"second");
        assert_eq!(b.file_name().unwrap(), "1a2b3c4d_qsl_2.jpg");
    }

    /// A symlink already at the name is not written through.
    #[cfg(unix)]
    #[test]
    fn a_symlink_at_the_name_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside.txt");
        std::fs::write(&target, b"keep").unwrap();
        let recv = dir.path().join("recv");
        std::fs::create_dir(&recv).unwrap();
        std::os::unix::fs::symlink(&target, recv.join("1a2b3c4d_x.txt")).unwrap();
        let p = save_new_file(&recv, "1a2b3c4d_x.txt", b"evil").unwrap();
        assert_eq!(p.file_name().unwrap(), "1a2b3c4d_x_2.txt");
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }

    // ---- frames fed straight into a station, as if heard off the air ---- //

    use super::Station;
    use crate::channel::{ChannelConfig, ChannelCore, InProcConnector};
    use crate::netproto::{Frame, Mode, b64e, crc32};
    use std::sync::Arc;
    use std::time::Duration;

    const ME: &str = "DL1ME";
    const OWNER: &str = "AA1AA";
    const OTHER: &str = "EV1L";

    async fn quiet_station(dir: &Path) -> Station<InProcConnector> {
        let core = ChannelCore::spawn(ChannelConfig::default());
        let cfg = super::StationConfig {
            beacon_interval: Duration::from_secs(3600),
            beacon_timeout: Duration::from_secs(3600),
            lost_timeout: Duration::from_secs(3600),
            remove_timeout: Duration::from_secs(3600),
            received_dir: dir.to_path_buf(),
            ..Default::default()
        };
        Station::start(InProcConnector::new(Arc::clone(&core), ME), ME, Mode::Qpsk, cfg)
            .await
            .unwrap()
    }

    fn meta(src: &str, id: &str, name: &str, total: usize) -> Frame {
        Frame::BulkMeta {
            src: src.into(),
            dst: "ALL".into(),
            transfer_id: id.into(),
            filename: name.into(),
            total_blocks: total,
            total_size: total * crate::netproto::BLOCK_SIZE,
        }
    }

    fn block(src: &str, id: &str, seq: usize, data: &[u8]) -> Frame {
        Frame::BulkBlock {
            src: src.into(),
            dst: "ALL".into(),
            transfer_id: id.into(),
            seq,
            data: b64e(data),
            crc: crc32(data),
        }
    }

    fn end(src: &str, id: &str) -> Frame {
        Frame::BulkEnd { src: src.into(), dst: "ALL".into(), transfer_id: id.into() }
    }

    /// Another station using a transfer's id can neither rename it, add
    /// blocks to it nor close it; the station that announced it still can.
    /// (END and STATUS go to their handlers directly: `handle_frame` spawns
    /// them, and the test would race the task.)
    #[tokio::test]
    async fn only_the_announcing_station_can_change_a_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let st = quiet_station(dir.path()).await;
        let sh = &st.shared;

        sh.handle_frame(meta(OWNER, "t1", "a.txt", 2)).await;
        sh.handle_frame(block(OWNER, "t1", 0, b"ab")).await;

        sh.handle_frame(meta(OTHER, "t1", "evil.sh", 1)).await;
        sh.handle_frame(block(OTHER, "t1", 1, b"zz")).await;
        sh.handle_frame(block(OTHER, "t1", 0, b"zz")).await;
        sh.on_bulk_end(end(OTHER, "t1")).await;
        {
            let s = sh.state.lock().unwrap();
            let t = &s.transfers_in["t1"];
            assert_eq!((t.src.as_str(), t.filename.as_str()), (OWNER, "a.txt"));
            assert_eq!(t.received.len(), 1);
            assert_eq!(t.received[&0], b"ab");
            assert!(!t.complete);
        }

        // The owner announcing it again keeps what has arrived.
        sh.handle_frame(meta(OWNER, "t1", "a.txt", 2)).await;
        assert_eq!(sh.state.lock().unwrap().transfers_in["t1"].received.len(), 1);

        sh.handle_frame(block(OWNER, "t1", 1, b"cd")).await;
        sh.on_bulk_end(end(OWNER, "t1")).await;
        let saved = sh.state.lock().unwrap().transfers_in["t1"].saved_path.clone().unwrap();
        assert_eq!(std::fs::read(saved).unwrap(), b"abcd");
    }

    /// A status for one of our transfers counts only from the station it
    /// went to.
    #[tokio::test]
    async fn only_the_addressee_answers_for_a_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let st = quiet_station(dir.path()).await;
        let sh = &st.shared;
        sh.state.lock().unwrap().transfers_out.insert(
            "t9".into(),
            super::TransferOut {
                transfer_id: "t9".into(),
                filename: "x".into(),
                dst: OWNER.into(),
                blocks: Default::default(),
                mode: Mode::Qpsk,
                arq_round: 0,
                sent: 0,
                done: false,
            },
        );
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        sh.status_waiters.lock().unwrap().insert("t9".into(), tx);
        let status = |src: &str| Frame::BulkStatus {
            src: src.into(),
            dst: ME.into(),
            transfer_id: "t9".into(),
            missing: vec![],
        };

        sh.on_bulk_status(status(OTHER)).await;
        assert!(rx.try_recv().is_err(), "a stranger's status was taken");
        sh.on_bulk_status(status(OWNER)).await;
        assert_eq!(rx.try_recv().unwrap(), Vec::<usize>::new());
    }

    // ---- what a station holds for other stations' files ---- //

    use super::{
        INCOMING_IDLE_LIMIT, MAX_FINISHED_INCOMING, MAX_OPEN_INCOMING, MAX_OPEN_INCOMING_BLOCKS,
        TransferIn, no_room_for, over_budget, prune_incoming,
    };
    use crate::netproto::MAX_BULK_BLOCKS;
    use std::collections::BTreeMap;
    use tokio::time::Instant;

    fn incoming(id: &str, total_blocks: usize, complete: bool, last_heard: Instant) -> TransferIn {
        TransferIn {
            transfer_id: id.into(),
            filename: "f".into(),
            total_blocks,
            src: OWNER.into(),
            dst: "ALL".into(),
            received: BTreeMap::new(),
            complete,
            saved_path: None,
            last_heard,
        }
    }

    #[test]
    fn idle_unfinished_and_surplus_finished_transfers_are_dropped() {
        let t0 = Instant::now();
        let later = t0 + INCOMING_IDLE_LIMIT + Duration::from_secs(1);
        let mut map = BTreeMap::new();
        map.insert("stale".into(), incoming("stale", 3, false, t0));
        map.insert("fresh".into(), incoming("fresh", 3, false, later));
        for n in 0..MAX_FINISHED_INCOMING + 5 {
            let id = format!("done{n:03}");
            map.insert(id.clone(), incoming(&id, 1, true, t0 + Duration::from_secs(n as u64)));
        }
        let expired = prune_incoming(&mut map, later);
        assert_eq!(expired, vec![("stale".to_string(), OWNER.to_string())]);
        assert!(map.contains_key("fresh"));
        assert_eq!(map.values().filter(|t| t.complete).count(), MAX_FINISHED_INCOMING);
        // The oldest finished ones went; idle finished ones are not "expired".
        assert!(!map.contains_key("done004") && map.contains_key("done005"));
    }

    #[test]
    fn new_transfers_are_refused_past_the_count_and_block_caps() {
        let now = Instant::now();
        let mut map = BTreeMap::new();
        for n in 0..MAX_OPEN_INCOMING {
            assert_eq!(no_room_for(&map, "new", 1), None, "transfer {n}");
            map.insert(format!("t{n}"), incoming(&format!("t{n}"), 1, false, now));
        }
        assert!(no_room_for(&map, "new", 1).is_some());
        // The one being replaced does not count against its replacement, and
        // finished ones do not count at all.
        assert_eq!(no_room_for(&map, "t0", 1), None);
        map.values_mut().for_each(|t| t.complete = true);
        assert_eq!(no_room_for(&map, "new", 1), None);

        let mut map = BTreeMap::new();
        let full = MAX_OPEN_INCOMING_BLOCKS / MAX_BULK_BLOCKS;
        for n in 0..full {
            map.insert(format!("t{n}"), incoming(&format!("t{n}"), MAX_BULK_BLOCKS, false, now));
        }
        assert!(no_room_for(&map, "new", 1).is_some());
    }

    /// A finished transfer keeps none of its blocks, and still shows as whole.
    #[tokio::test]
    async fn a_saved_transfer_lets_go_of_its_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let st = quiet_station(dir.path()).await;
        let sh = &st.shared;
        sh.handle_frame(meta(OWNER, "t1", "a.txt", 2)).await;
        sh.handle_frame(block(OWNER, "t1", 0, b"ab")).await;
        sh.handle_frame(block(OWNER, "t1", 1, b"cd")).await;
        sh.on_bulk_end(end(OWNER, "t1")).await;
        let t = sh.state.lock().unwrap().transfers_in["t1"].clone();
        assert!(t.complete && t.received.is_empty());
        assert_eq!(std::fs::read(t.saved_path.unwrap()).unwrap(), b"abcd");
        let snap = sh.snapshot();
        assert_eq!((snap.transfers_in[0].have, snap.transfers_in[0].total), (2, 2));
    }

    /// Past the cap, a station's BULK_META is ignored and its blocks with it.
    #[tokio::test]
    async fn a_flood_of_announcements_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        let st = quiet_station(dir.path()).await;
        let sh = &st.shared;
        for n in 0..MAX_OPEN_INCOMING + 3 {
            sh.handle_frame(meta(OTHER, &format!("f{n}"), "x", 2)).await;
            sh.handle_frame(block(OTHER, &format!("f{n}"), 0, b"zz")).await;
        }
        assert_eq!(sh.state.lock().unwrap().transfers_in.len(), MAX_OPEN_INCOMING);
    }

    #[test]
    fn the_receive_folder_stops_at_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), [0u8; 600]).unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert_eq!(over_budget(dir.path(), 400, 1000), None);
        assert_eq!(over_budget(dir.path(), 401, 1000), Some(600));
    }
}
