//! Shared HPSDR connection handle and the protocol-dispatch open path. Each
//! protocol (1 = Metis, 2 = new) runs its own blocking UDP thread; both stream
//! RX I/Q into a ring, packetize TX I/Q from a ring, and keep the radio alive.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::discovery;
use crate::{protocol1, protocol2};
use sdroxide_types::{HpsdrIoRxInput, HpsdrOcPlan};

/// Host→radio TX I/Q rate on **Protocol 1**. The EP2 stream (speaker audio +
/// TX I/Q) is fixed at 48 kHz by the spec regardless of the RX/DDC rate — the
/// radio drains it at 48 ksps no matter how fast EP6 comes back.
pub const TX_RATE_HZ: u32 = 48_000;

/// Host→radio TX I/Q rate on **Protocol 2**. The DUC is fed at 192 kHz, four
/// times Protocol 1's rate, and the board drains the transmit FIFO at exactly
/// that: piHPSDR's `new_protocol_txiq_thread` ships one 240-sample datagram
/// every 1250 µs (240 / 0.00125 s = 192000), its simulator empties the modelled
/// FIFO at `192000.0` samples a second, and rustyHPSDR — the reference these
/// offsets came from — sets `output_rate = 192000` for protocol 2 against
/// 48000 for protocol 1.
///
/// sdroxide fed the DUC at 48 kHz on both protocols until issue #440. The
/// packets were well-formed and the board accepted them, so nothing reported an
/// error; it simply ran the transmit FIFO dry three samples in four. A carrier
/// survives that — a tune is one sample value repeated, so starving it changes
/// nothing, which is why TUNE was always clean — but speech came out chopped
/// and unintelligible. That is the shape of the bug to recognise: **clean tune,
/// garbled voice, on transmit only**.
pub const TX_RATE_HZ_P2: u32 = 192_000;

/// The TX I/Q rate `protocol` drains its transmit stream at.
pub fn tx_rate_for_protocol(protocol: u8) -> u32 {
    if protocol == 2 { TX_RATE_HZ_P2 } else { TX_RATE_HZ }
}
/// Resend keep-alive/high-priority state at least this often so the radio's
/// watchdog does not stop the stream.
pub(crate) const WATCHDOG: Duration = Duration::from_millis(50);
/// How often a protocol thread emits an RX throughput line (`RUST_LOG=…=debug`).
pub(crate) const STATS_INTERVAL: Duration = Duration::from_secs(2);

/// Front-end LNA gain range of the Hermes-Lite 2 (the AD9866's LNA/PGA), in dB.
/// The wire value is `dB + 12`, so 0..=60 spans this range in 1 dB steps.
pub const LNA_GAIN_MIN_DB: f64 = -12.0;
pub const LNA_GAIN_MAX_DB: f64 = 48.0;
/// LNA gain used when nothing else is configured. Mid-scale: enough sensitivity
/// on a quiet band without clipping the ADC on a real antenna at night.
pub const LNA_GAIN_DEFAULT_DB: f64 = 20.0;
/// Name of the RX gain element exposed to the UI for that LNA. Defined in
/// `sdroxide-types` so the wasm-safe settings UI can name the same element.
pub const LNA_GAIN_ELEMENT: &str = sdroxide_types::HpsdrConfig::LNA_GAIN_ELEMENT;

/// Whether a board name reported by discovery is a Hermes-Lite.
///
/// The Hermes-Lite gateware repurposes several Protocol 1 register fields that
/// mean something else entirely on a Metis/Hermes/Angelia board — the front-end
/// gain in register `0x0A` and the PA/T-R bits in register `0x09` among them —
/// so every one of those writes is gated on this.
pub fn board_is_hermes_lite(board: &str) -> bool {
    board.starts_with("Hermes-Lite")
}

/// Whether a board has a front-end gain this crate knows how to command
/// (register `0x0A`, C4). Other P1 boards use that register for Alex/attenuator
/// settings, so we must not write it there.
pub fn board_has_lna_gain(board: &str) -> bool {
    board_is_hermes_lite(board)
}

/// Whether a board can have an N2ADR HL2IOBoard on it.
///
/// The IO board is a Hermes-Lite 2 accessory: it hangs off that board's I2C bus
/// and its receive-input switching is an HL2 arrangement. No Metis, Hermes,
/// Angelia, Orion or Saturn has one, so anything that names the IO board — a
/// setting, a warning — has to ask this first rather than say it to every
/// board in the family (issue #518).
pub fn board_has_io_board(board: &str) -> bool {
    board_is_hermes_lite(board)
}

/// Whether a board is an ANAN-7000/8000 (Orion 2) or ANAN-G2 (Saturn).
///
/// These two are the boards with **two** ADCs and two Alex filter chains, and
/// their filter chain is laid out differently from every other board's: band-
/// pass filters on receive instead of high-pass ones, and a receive path that
/// does not run through the transmit low-pass filters. Both facts change what
/// goes into the Protocol 2 packets, so they are one question asked in one
/// place.
///
/// Matched by substring, because the name this crate carries is the *display*
/// name discovery built — "Orion 2 (ANAN-7000/8000)", "Saturn (ANAN-G2)" — and
/// the equality test that used to stand in for this (`"Saturn" | "Orion2"`)
/// could never be true of either of them. That is why every Saturn and ANAN-7000
/// was told in its General packet that it had one Alex chain rather than two.
pub fn board_is_orion2_class(board: &str) -> bool {
    board.starts_with("Orion 2") || board.starts_with("Saturn")
}

/// Clamp a dB value to the LNA range and encode it as the 6-bit wire value.
pub(crate) fn lna_gain_code(db: f64) -> u8 {
    (db.clamp(LNA_GAIN_MIN_DB, LNA_GAIN_MAX_DB) - LNA_GAIN_MIN_DB).round() as u8
}

/// What each radio said the last time it answered a discovery probe, so a probe
/// that goes unanswered can fall back to fact instead of guessing. See the
/// `None` arm of [`HpsdrBoard::open`] for why probes get lost.
static LAST_PROBE: Mutex<Option<HashMap<Ipv4Addr, (String, u8)>>> = Mutex::new(None);

fn remember_probe(ip: Ipv4Addr, board: &str, protocol: u8) {
    let mut g = LAST_PROBE.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new).insert(ip, (board.to_string(), protocol));
}

fn recall_probe(ip: Ipv4Addr) -> Option<(String, u8)> {
    let g = LAST_PROBE.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref()?.get(&ip).cloned()
}

/// Which connection currently owns each radio.
///
/// Apply/reconnect builds the replacement connection *before* releasing the old
/// one — that ordering is deliberate, so a configuration that cannot be opened
/// leaves the working radio running. For a single-client board like a Metis or
/// Hermes-Lite it means the two overlap: the new connection sends its run
/// command and the board re-targets its stream to the new socket, and only then
/// does the old connection get dropped. If that departing connection sends the
/// protocol's "stop streaming" command on its way out, it switches the radio off
/// underneath the connection that just replaced it — the stream never starts,
/// and the operator has to quit and relaunch.
///
/// So each connection takes a ticket when it opens, and only the holder of the
/// newest ticket for that radio is allowed to stop the stream.
static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);
static CURRENT_CONNECTION: Mutex<Option<HashMap<IpAddr, u64>>> = Mutex::new(None);

/// Register a newly opened connection as the owner of `radio`, returning its
/// ticket. Any connection opened earlier is superseded from this moment.
fn claim_connection(radio: IpAddr) -> u64 {
    let id = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
    let mut g = CURRENT_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new).insert(radio, id);
    id
}

/// Whether `id` still owns `radio` — i.e. whether this connection may tell the
/// radio to stop streaming.
pub(crate) fn owns_connection(radio: IpAddr, id: u64) -> bool {
    let g = CURRENT_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().and_then(|m| m.get(&radio)).copied() == Some(id)
}

/// Format the first `n` bytes of a datagram as spaced uppercase hex, for the
/// diagnostic logs that let a remote tester compare on-wire bytes against the
/// OpenHPSDR spec (the wire offsets in this crate are not hardware-verified).
pub(crate) fn hex_head(bytes: &[u8], n: usize) -> String {
    bytes.iter().take(n).map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

/// Periodic RX throughput/health accounting for a protocol thread. Counts
/// decoded I/Q datagrams and unrecognized datagrams, emitting one `debug` line
/// per [`STATS_INTERVAL`] so a tester can see whether I/Q is actually flowing —
/// and at what rate — without a per-packet log flood. A wrong sample rate or a
/// bad decode offset shows up immediately as an implausible ksps figure.
pub(crate) struct RxStats {
    proto: u8,
    /// Nominal RX rate, so the measured long-run rate can be quoted as an error
    /// in ppm — that number is the board's master clock measured against the
    /// host's, and it tells you whether a tuning error scales with frequency
    /// (a clock problem) or is a fixed offset (everything else).
    nominal_hz: f64,
    started: Instant,
    since: Instant,
    win_datagrams: u64,
    win_samples: u64,
    win_other: u64,
    win_lost: u64,
    win_dropped: u64,
    /// Samples discarded while the receiver that owns this ring was keyed.
    /// Counted apart from `win_dropped` because they are not a fault: see
    /// [`RxStats::on_dropped_keyed`].
    win_keyed: u64,
    total_datagrams: u64,
    total_samples: u64,
    total_lost: u64,
    total_dropped: u64,
    total_keyed: u64,
    /// Complex samples in the last good datagram: what a lost one would have
    /// carried, so the clock figure can count the holes as time that passed.
    last_pairs: u64,
    /// Largest sequence gap seen in the window, in datagrams.
    win_max_gap: u64,
    /// Scheduling of the thread itself, recorded by Protocol 1 only (see
    /// [`RxStats::on_loop`] and [`RxStats::on_ep2`]).
    last_loop: Option<Instant>,
    win_max_loop_gap: Duration,
    win_max_ep2_late: Duration,
    win_ep2_resyncs: u64,
}

impl RxStats {
    pub(crate) fn new(proto: u8, nominal_hz: f64) -> Self {
        RxStats {
            proto,
            nominal_hz,
            started: Instant::now(),
            since: Instant::now(),
            win_datagrams: 0,
            win_samples: 0,
            win_other: 0,
            win_lost: 0,
            win_dropped: 0,
            win_keyed: 0,
            total_datagrams: 0,
            total_samples: 0,
            total_lost: 0,
            total_dropped: 0,
            total_keyed: 0,
            last_pairs: 0,
            win_max_gap: 0,
            last_loop: None,
            win_max_loop_gap: Duration::ZERO,
            win_max_ep2_late: Duration::ZERO,
            win_ep2_resyncs: 0,
        }
    }

    /// Record a decoded I/Q datagram carrying `pairs` complex samples.
    pub(crate) fn on_iq(&mut self, pairs: usize) {
        self.win_datagrams += 1;
        self.total_datagrams += 1;
        self.win_samples += pairs as u64;
        self.total_samples += pairs as u64;
        self.last_pairs = pairs as u64;
    }

    /// Note that the network thread went round its loop at `now`. The longest
    /// gap between two rounds in a window says whether the thread itself was
    /// ever stalled long enough to matter (issue #553: loss that depends on the
    /// machine and the sample rate, and on nothing the kernel counts).
    pub(crate) fn on_loop(&mut self, now: Instant) {
        if let Some(prev) = self.last_loop {
            self.win_max_loop_gap = self.win_max_loop_gap.max(now.saturating_duration_since(prev));
        }
        self.last_loop = Some(now);
    }

    /// Note that an EP2 datagram went out `late` after it was due, and whether
    /// the schedule had to be restarted because it was more than a period behind
    /// (which silently skips datagrams the radio expected).
    pub(crate) fn on_ep2(&mut self, late: Duration, resynced: bool) {
        self.win_max_ep2_late = self.win_max_ep2_late.max(late);
        if resynced {
            self.win_ep2_resyncs += 1;
        }
    }

    /// Timing of this thread over the window, empty when nothing was recorded
    /// (Protocol 2 does not record it).
    fn timing_note(&self) -> String {
        if self.last_loop.is_none() {
            return String::new();
        }
        format!(
            "; thread: longest loop gap {:.1} ms, EP2 up to {:.1} ms late, {} EP2 resync(s)",
            self.win_max_loop_gap.as_secs_f64() * 1e3,
            self.win_max_ep2_late.as_secs_f64() * 1e3,
            self.win_ep2_resyncs,
        )
    }

    /// Record a datagram that was not a recognized I/Q frame.
    pub(crate) fn on_other(&mut self) {
        self.win_other += 1;
    }

    /// Record `n` datagrams the radio sent that never arrived (sequence gap).
    pub(crate) fn on_lost(&mut self, n: u64) {
        self.win_lost += n;
        self.total_lost += n;
        self.win_max_gap = self.win_max_gap.max(n);
    }

    /// Samples the radio produced so far, received or not. The sample clock is
    /// measured on this: a datagram that never arrived is still time that went
    /// by, and counting only what arrived read every loss as a slow board
    /// (-1100 ppm in issue #553, from a board that was within 40 ppm).
    fn samples_elapsed(&self) -> u64 {
        self.total_samples + self.total_lost * self.last_pairs
    }

    /// Record `pairs` complex samples discarded because the RX ring was full
    /// while the receiver was being read — a genuine overrun.
    pub(crate) fn on_dropped(&mut self, pairs: usize) {
        self.win_dropped += pairs as u64;
        self.total_dropped += pairs as u64;
    }

    /// Record `pairs` complex samples discarded because the RX ring was full
    /// while this receiver was keyed.
    ///
    /// The engine stops reading a keyed receiver for the length of the over and
    /// throws the backlog away on unkey (`IqSource::discard_pending_rx`), while
    /// the board keeps streaming RX regardless — neither protocol can pause it.
    /// So the ring fills within its own depth of keying down and every datagram
    /// after that is discarded: expected, at exactly the RX rate, for as long as
    /// the operator transmits. Counting these as overruns turned a normal over
    /// into a warning that blamed the DSP thread and advised a lower sample
    /// rate, and left the running total reading as transmit time.
    pub(crate) fn on_dropped_keyed(&mut self, pairs: usize) {
        self.win_keyed += pairs as u64;
        self.total_keyed += pairs as u64;
    }

    /// The board's sample clock measured against the host's, in ppm, once
    /// enough time has passed for the figure to mean anything. The same
    /// oscillator drives the NCO, so this is also the tuning error in ppm: a
    /// board reading a few ppm here cannot be more than a few Hz off frequency
    /// at HF, which rules a clock fault in or out on the spot.
    fn clock_error(&self) -> String {
        let dt = self.started.elapsed().as_secs_f64();
        // Below ~20 s the host's own scheduling jitter dominates the figure.
        if dt < 20.0 || self.total_samples == 0 || self.nominal_hz <= 0.0 {
            return "clock: measuring".to_string();
        }
        let measured = self.samples_elapsed() as f64 / dt;
        let ppm = (measured / self.nominal_hz - 1.0) * 1e6;
        format!(
            "clock: {measured:.0} sps, {ppm:+.0} ppm vs nominal (≈{:+.0} Hz at 14 MHz)",
            14.0e6 * ppm / 1e6
        )
    }

    /// What was discarded while keyed in this window, phrased so it cannot be
    /// read as a fault. Empty when the operator did not transmit.
    fn keyed_note(&self) -> String {
        if self.win_keyed == 0 {
            return String::new();
        }
        format!(
            "; {} sample(s) discarded while keyed (expected — RX is not read during \
             transmit); {} discarded while keyed in total",
            self.win_keyed, self.total_keyed,
        )
    }

    /// Emit a throughput line if the reporting interval has elapsed. Lost or
    /// dropped samples raise it to `warn`: both corrupt the audio and the
    /// waterfall, and neither is otherwise visible from the outside. Samples
    /// discarded while keyed do not (see [`RxStats::on_dropped_keyed`]) — they
    /// ride along on whichever line is emitted.
    pub(crate) fn tick(&mut self) {
        let dt = self.since.elapsed();
        if dt < STATS_INTERVAL {
            return;
        }
        let ksps = self.win_samples as f64 / dt.as_secs_f64() / 1000.0;
        if self.win_lost > 0 || self.win_dropped > 0 {
            tracing::warn!(
                "HPSDR P{} RX: {} datagrams, {} samples ({:.1} ksps) over {:.2}s; \
                 {} datagram(s) LOST on the network (largest gap {}), {} sample(s) DROPPED \
                 (RX ring full — the DSP thread is not keeping up; try a lower sample rate); \
                 {} unrecognized; totals {} lost / {} dropped; {}{}{}",
                self.proto,
                self.win_datagrams,
                self.win_samples,
                ksps,
                dt.as_secs_f64(),
                self.win_lost,
                self.win_max_gap,
                self.win_dropped,
                self.win_other,
                self.total_lost,
                self.total_dropped,
                self.clock_error(),
                self.timing_note(),
                self.keyed_note(),
            );
        } else {
            tracing::debug!(
                "HPSDR P{} RX: {} datagrams, {} samples ({:.1} ksps) over {:.2}s; \
                 {} unrecognized; totals {} datagrams / {} samples; {}{}{}",
                self.proto,
                self.win_datagrams,
                self.win_samples,
                ksps,
                dt.as_secs_f64(),
                self.win_other,
                self.total_datagrams,
                self.total_samples,
                self.clock_error(),
                self.timing_note(),
                self.keyed_note(),
            );
        }
        self.since = Instant::now();
        self.win_datagrams = 0;
        self.win_samples = 0;
        self.win_other = 0;
        self.win_lost = 0;
        self.win_max_gap = 0;
        self.win_dropped = 0;
        self.win_keyed = 0;
        self.win_max_loop_gap = Duration::ZERO;
        self.win_max_ep2_late = Duration::ZERO;
        self.win_ep2_resyncs = 0;
    }
}

/// The local UDP socket RX I/Q arrives on, with the largest receive buffer the
/// system will give it.
///
/// **The default is sized for control traffic, not for an IQ stream.** Linux
/// hands out about 212 KB and Windows as little as 64 KB; at 384 ksample/s a
/// second of interleaved stereo is 1.5 MB, so the buffer holds a tenth of a
/// second on Linux and forty milliseconds on Windows. Any stall longer than
/// that — a repaint, a scan, a page fault, a resume from idle — is a burst of
/// datagrams the kernel throws away before the loop can read them, and the
/// radio goes on sending, so the gap is silent and permanent. Reported by
/// DK8JV as a handful of datagrams lost "almost precisely every two seconds",
/// which is exactly how a periodic stall shows up against a two-second
/// statistics window (issue #388).
///
/// Asked for four megabytes and **the granted size is logged**, because that is
/// the number that decides how long a stall can last: on Linux the kernel
/// doubles the request and then caps it at `net.core.rmem_max`, which is 212 KB
/// on a stock kernel and cannot be raised from inside a process. A log line
/// that says `recv buffer 425984 bytes` is the operator's evidence that the
/// limit is theirs to raise.
fn receive_socket() -> std::io::Result<UdpSocket> {
    const WANT: usize = 4 * 1024 * 1024;
    // Best effort at every step: a system that refuses the size still streams,
    // it just streams with the buffer it gave us.
    let socket = match socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!("HPSDR: socket2 unavailable ({e}); using a plain UDP socket");
            return UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0));
        }
    };
    if let Err(e) = socket.set_recv_buffer_size(WANT) {
        tracing::debug!("HPSDR: asking for a {WANT}-byte receive buffer failed: {e}");
    }
    socket.bind(&std::net::SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)).into())?;
    match socket.recv_buffer_size() {
        Ok(got) => tracing::info!(
            "HPSDR: UDP receive buffer {got} bytes (~{:.0} ms of a 384 ksps stereo stream)",
            got as f64 / 1_536_000.0 * 1000.0
        ),
        Err(e) => tracing::debug!("HPSDR: could not read back the receive buffer size: {e}"),
    }
    Ok(socket.into())
}

/// What the receive thread hands to a protocol loop.
pub(crate) enum RxMsg {
    /// One datagram exactly as it came off the socket, and where it came from
    /// (Protocol 2 tells its DDCs apart by source port).
    Datagram(Vec<u8>, std::net::SocketAddr),
    /// The socket failed; the loop shuts the stream down.
    Failed(std::io::Error),
}

/// Sets a flag when dropped, so the receive thread stops however the protocol
/// loop returns.
pub(crate) struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Datagrams the receive thread may hold for a loop that has stalled: about
/// three seconds of a 384 ksps Protocol 1 stream. Past that the loop is gone for
/// good and the sequence tracker reports the hole, so a full queue just drops.
const RX_QUEUE: usize = 8192;

/// How long the receive thread's socket waits before it looks at its stop flag.
const RX_POLL: Duration = Duration::from_millis(100);

/// Read the radio's datagrams on a thread of its own, with a plain blocking
/// `recv_from`, and return the channel they arrive on plus the guard that stops
/// the thread when dropped.
///
/// **Why not read in the protocol loop.** Both loops used to read with a 2 ms
/// (500 µs while keyed) socket timeout so they could also pace the uplink and
/// poll their control channel. On Windows a receive that times out is cancelled,
/// and a datagram completing at that instant can be lost — Winsock's own
/// documentation says the socket is in an "indeterminate state" after a
/// timeout. DK8JV's Wireshark capture at 96 ksps showed every one of 33 706
/// datagrams reaching the network card in order, while the same stream read
/// through the timeout lost about one in 250 (issue #553). The loss fell with
/// the datagram interval: nothing at 192 and 384 ksps (under a millisecond
/// between datagrams, so the timeout never fires), most at 48 ksps (2.6 ms, so
/// it fires on every round).
///
/// Here the only timeout is [`RX_POLL`], long enough that it fires only when the
/// radio has gone quiet — when there is nothing to lose — and exists so the
/// thread notices the stop flag. The protocol loop waits on the channel instead,
/// whose timeout is the loop's own and touches no socket.
///
/// The socket's read timeout is one option for every handle, so from here on it
/// is the receive thread's alone: the loop must only send on its handle.
///
/// `sdroxide-smartsdr` has its own copy of this (`udp_rx.rs`, for its VITA-49
/// socket); the two should change together.
pub(crate) fn start_receiver(
    socket: &UdpSocket,
    name: &str,
) -> std::io::Result<(Receiver<RxMsg>, StopOnDrop)> {
    let stop = Arc::new(AtomicBool::new(false));
    let guard = StopOnDrop(stop.clone());
    let rx = spawn_receiver(socket.try_clone()?, stop, RX_POLL, name)?;
    Ok((rx, guard))
}

fn spawn_receiver(
    socket: UdpSocket,
    stop: Arc<AtomicBool>,
    poll: Duration,
    name: &str,
) -> std::io::Result<Receiver<RxMsg>> {
    socket.set_read_timeout(Some(poll))?;
    let (tx, rx) = crossbeam_channel::bounded(RX_QUEUE);
    std::thread::Builder::new().name(name.to_string()).spawn(move || {
        let mut buf = [0u8; 2048];
        while !stop.load(Ordering::Relaxed) {
            match socket.recv_from(&mut buf) {
                Ok((n, src)) => {
                    if let Err(crossbeam_channel::TrySendError::Disconnected(_)) =
                        tx.try_send(RxMsg::Datagram(buf[..n].to_vec(), src))
                    {
                        return;
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => {
                    let _ = tx.send(RxMsg::Failed(e));
                    return;
                }
            }
        }
    })?;
    Ok(rx)
}

/// Follows a radio→host datagram sequence counter and reports how many
/// datagrams went missing. UDP loss on a busy 100 Mbit link is the usual cause
/// of a stream that runs at the right rate but sounds torn up, and nothing else
/// in the pipeline can tell a gap from real signal.
pub(crate) struct SeqTracker {
    next: Option<u32>,
}

impl SeqTracker {
    pub(crate) fn new() -> Self {
        SeqTracker { next: None }
    }

    /// Feed the sequence number of a freshly received datagram; returns the
    /// number of datagrams missing before it. A backwards or wildly forward jump
    /// (radio restarted its counter, or a reordered datagram) resynchronizes
    /// silently rather than reporting a nonsense gap.
    pub(crate) fn observe(&mut self, seq: u32) -> u32 {
        let lost = match self.next {
            None => 0,
            Some(expected) => {
                let gap = seq.wrapping_sub(expected);
                if gap > u32::MAX / 2 { 0 } else { gap }
            }
        };
        self.next = Some(seq.wrapping_add(1));
        lost
    }

    /// The sequence number the next datagram should carry, `None` before the
    /// first one. Read *before* [`SeqTracker::observe`] to log a gap.
    pub(crate) fn expected(&self) -> Option<u32> {
        self.next
    }
}

/// The most datagrams a gap is filled for. Beyond it the radio stalled or
/// restarted, and padding that much silence would only delay the signal.
pub(crate) const MAX_FILL_DATAGRAMS: u32 = 256;

/// Write `floats` zeros (an even count: whole I/Q pairs) into the RX ring where
/// datagrams went missing, so everything after the hole keeps its place in
/// time. Without it a loss shortens the stream: a fax line slips a few samples
/// per datagram (the slant of issue #553), a WSPR or FT8 slot starts early.
///
/// All or nothing, like [`push_iq`], and silent when the ring has no room: it is
/// a courtesy to the decoders, never a reason to report an overrun.
pub(crate) fn fill_gap(rx: &mut Producer<f32>, floats: usize) -> bool {
    let Ok(mut chunk) = rx.write_chunk(floats & !1) else {
        return false;
    };
    let (head, tail) = chunk.as_mut_slices();
    head.fill(0.0);
    tail.fill(0.0);
    chunk.commit_all();
    true
}

/// Push one datagram's interleaved I/Q into the RX ring, keeping I and Q
/// paired: if the ring cannot take the whole datagram, the datagram is dropped
/// whole. Pushing what fits would leave the ring one float out of step, which
/// swaps I with Q for the rest of the session — a mirrored, unusable spectrum
/// that looks like a protocol bug rather than the buffer overrun it is.
///
/// `keyed` says whether *this ring's* receiver is transmitting, which decides
/// how a full ring is accounted for — a fault, or the normal cost of an over.
/// It is deliberately not a reason to skip the push: the samples are still
/// offered, and it is the reader's business whether it wants them.
///
/// Returns whether the datagram was taken, which is how a caller tells that the
/// reader has come back and started draining again.
pub(crate) fn push_iq(
    rx: &mut Producer<f32>,
    iq: &[f32],
    stats: &mut RxStats,
    keyed: bool,
) -> bool {
    // A chunk write is all-or-nothing, so the ring can never end up holding a
    // partial datagram however the timing falls.
    let Ok(mut chunk) = rx.write_chunk(iq.len()) else {
        if keyed {
            stats.on_dropped_keyed(iq.len() / 2);
        } else {
            stats.on_dropped(iq.len() / 2);
        }
        return false;
    };
    let (head, tail) = chunk.as_mut_slices();
    head.copy_from_slice(&iq[..head.len()]);
    tail.copy_from_slice(&iq[head.len()..]);
    chunk.commit_all();
    true
}

#[derive(Debug, thiserror::Error)]
pub enum HpsdrError {
    #[error("network I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Msg(String),
}

/// Result of delivering an ATU command to the Pico over I2C.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HpsdrAtuCommandResult {
    /// The network thread or I/O board rejected the request before the write.
    Rejected,
    /// The Pico acknowledged the I2C write. This is not tune completion.
    Acknowledged,
    /// The I2C write did not receive an acknowledgement before giving up.
    Failed,
}

/// Control messages from the handles to the network thread.
pub(crate) enum Ctrl {
    /// A DDC stream coming up: store its ring + liveness clock, enable it on
    /// the board and (re)state the DDC configuration. Protocol 1 has exactly
    /// one stream, DDC 0.
    Attach {
        ddc: u8,
        ring: Producer<f32>,
        last_rx_ms: RxClock,
        /// Set while *this stream's* engine is transmitting and therefore not
        /// reading it — see `IqSource::set_rx_paused`. Per DDC rather than per
        /// connection: a second radio tab on another DDC is a different engine
        /// keying at a different time, and one of them being on the air says
        /// nothing about whether the other's ring is being drained.
        rx_paused: Arc<AtomicBool>,
    },
    /// A DDC stream going away (its radio tab closed, or its source is being
    /// rebuilt).
    Detach {
        ddc: u8,
    },
    RxFreq {
        ddc: u8,
        hz: f64,
    },
    /// Where the *dial* is, when a transverter has left the radio somewhere
    /// else. Only the accessory board's band code reads it: a decoder driving
    /// filters and antenna relays has to follow the band on the air, not the
    /// I.F. the radio is tuned to (issue #278). `None` puts it back on the
    /// hardware frequency, which is the ordinary case.
    BandDial(Option<f64>),
    /// Front-end LNA gain in dB (Hermes-Lite 2 only; ignored elsewhere).
    RxGain(f64),
    /// Where an HL2IOBoard takes its receive signal from — its `REG_RF_INPUTS`
    /// — changed while running, because the antenna memory keeps it per band
    /// (issue #292). Protocol 1 only; there is no accessory bus on Protocol 2.
    IoRxInput(HpsdrIoRxInput),
    /// Request an antenna tuner operation (Protocol 1 accessory board only).
    /// The reply reports whether the I2C write reached the Pico, not tune completion.
    AtuTune(std::sync::mpsc::Sender<HpsdrAtuCommandResult>),
    AtuBypass(std::sync::mpsc::Sender<HpsdrAtuCommandResult>),
    /// The Hermes-Lite 2's onboard PA switched while running, because the PA
    /// setting follows the band (issue #444). Protocol 1 Hermes-Lite only.
    PaEnable(bool),
    /// Where the radio *would* transmit, sent while receiving so an accessory
    /// board can switch bands before the operator keys. Loads the TX NCO
    /// register too, which is harmless: it does nothing until MOX.
    TxFreq(f64),
    TxOn(f64),
    TxOff,
    Shutdown,
}

/// Liveness shared between a protocol thread and its handle: milliseconds since
/// the connection opened at the moment the radio last delivered I/Q, or 0 if it
/// never has. Written by the network thread rather than by the reader, so a long
/// transmission — during which nothing drains the RX ring — is not mistaken for
/// a radio that has gone away.
pub(crate) type RxClock = Arc<AtomicU64>;

/// Automatic overload protection: back the front-end gain off while the board
/// reports its converter overflowing, and let it back up once it stops.
///
/// A direct-sampling front end has no mixer and no preselector in front of the
/// converter — a Hermes-Lite 2 puts the whole of 0–38 MHz onto a 12-bit ADC at
/// once — so a broadcast transmitter a band away can drive it into overflow
/// while the band the operator is looking at shows nothing wrong at all. What
/// it looks like from the operating position is a noise floor that climbed and
/// signals that stopped decoding, which is not a fault anybody diagnoses
/// quickly. The board itself knows: the flag is in the status bytes it sends
/// with every frame.
///
/// **Fast attack, slow decay.** The gain comes down every `attack` while the
/// flag is set and goes back up every `decay` once it has been clear for that
/// long, with `decay` two orders of magnitude the longer of the two. That
/// asymmetry is the design rather than a tuning choice, and it is what
/// PowerSDR's "Auto S-Att" and N1GP's HermesIntf have both used: retreat
/// immediately, because every millisecond of overflow is a receiver full of
/// intermodulation; return slowly, because whatever caused it — a neighbour
/// keying, a broadcaster coming up at dusk — has usually not gone away, and a
/// loop that recovered as fast as it retreated would spend the evening
/// oscillating across the threshold.
///
/// **Nothing happens while transmitting.** A board's own transmitter leaks into
/// its receiver, and reading that as a receive overload would wind the gain
/// down through every over and hand the operator a deaf receiver on unkey.
///
/// See `HpsdrConfig::auto_gain` for the operator's side of it (issue #362).
#[derive(Debug, Clone, Copy)]
pub struct AutoGain {
    pub enabled: bool,
    pub step_db: f64,
    pub attack: Duration,
    pub decay: Duration,
    /// Bounds the loop may move between, already the right way round.
    pub min_db: f64,
    pub max_db: f64,
    /// When the gain was last moved by the loop.
    last_step: Option<Instant>,
    /// When the board last reported the converter overflowing, transmit
    /// excluded. `None` means it never has on this connection.
    last_overload: Option<Instant>,
    /// Overflow reports since the connection opened, whether or not the loop is
    /// switched on — the counter an operator diagnosing a marginal antenna or
    /// preamplifier wants (issue #362, item 7).
    pub events: u64,
}

/// What one look at the loop decided.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AutoGainStep {
    /// Nothing to do this time round.
    Hold,
    /// Move the front-end gain to this many dB.
    Set(f64),
}

impl AutoGain {
    pub fn new(
        enabled: bool,
        step_db: f64,
        attack_ms: u32,
        decay_ms: u32,
        min_db: f64,
        max_db: f64,
    ) -> Self {
        AutoGain {
            enabled,
            // A step of zero would spin the loop against a gain that never
            // moves; a step wider than the whole range is one jump to a rail.
            step_db: step_db.clamp(0.5, 12.0),
            // Floors rather than the raw figures: an attack shorter than the
            // register rotation takes to reach the board would queue writes
            // faster than they can be sent.
            attack: Duration::from_millis(u64::from(attack_ms).max(20)),
            decay: Duration::from_millis(u64::from(decay_ms).max(100)),
            min_db: min_db.min(max_db),
            max_db: min_db.max(max_db),
            last_step: None,
            last_overload: None,
            events: 0,
        }
    }

    /// Record what the board said in one status frame. Counted even with the
    /// loop switched off, because the count is worth having on its own.
    pub fn observe(&mut self, overload: bool, transmitting: bool, now: Instant) {
        if !overload || transmitting {
            return;
        }
        self.events += 1;
        self.last_overload = Some(now);
    }

    /// True while the board has reported an overflow recently enough to still
    /// be describing the present — what the indicator lights on. One frame's
    /// flag is a moment long, and a light that followed it exactly would be
    /// invisible.
    pub fn overloading(&self, now: Instant) -> bool {
        self.last_overload.is_some_and(|t| now.duration_since(t) < OVERLOAD_HOLD)
    }

    /// Where the gain should be now, given where it is.
    pub fn step(&mut self, gain_db: f64, transmitting: bool, now: Instant) -> AutoGainStep {
        if !self.enabled || transmitting {
            return AutoGainStep::Hold;
        }
        let since_step = self.last_step.map(|t| now.duration_since(t));
        // Down: the flag is set now, or was within the last attack interval —
        // the status frame carrying it need not be the one this look landed on.
        let overloading = self.last_overload.is_some_and(|t| now.duration_since(t) < self.attack);
        if overloading {
            if since_step.is_some_and(|d| d < self.attack) || gain_db <= self.min_db {
                return AutoGainStep::Hold;
            }
            self.last_step = Some(now);
            return AutoGainStep::Set((gain_db - self.step_db).max(self.min_db));
        }
        // Up: only once the band has been quiet for a whole decay interval, and
        // only one step per interval. Both tests, not either: the first is the
        // hysteresis that stops a marginal signal walking the gain up and down
        // across the threshold, the second is the rate limit.
        if gain_db >= self.max_db {
            return AutoGainStep::Hold;
        }
        let quiet = self.last_overload.is_none_or(|t| now.duration_since(t) >= self.decay);
        if !quiet || since_step.is_some_and(|d| d < self.decay) {
            return AutoGainStep::Hold;
        }
        // Nothing to recover from: a connection that has never overloaded must
        // not walk the operator's gain up to the ceiling on its own.
        if self.last_overload.is_none() {
            return AutoGainStep::Hold;
        }
        self.last_step = Some(now);
        AutoGainStep::Set((gain_db + self.step_db).min(self.max_db))
    }
}

/// How long after the board's last overflow report the indicator stays lit.
///
/// Long enough to be seen — a flag that is set for one frame in a stream
/// arriving hundreds of times a second is invisible otherwise — and short
/// enough that a light still on means the front end is still in trouble.
pub const OVERLOAD_HOLD: Duration = Duration::from_millis(1500);

/// Snapshot of the generic antenna tuner's discovery and runtime status.
///
/// `present` is None until discovery has completed or if the interface
/// is unsupported. `raw_status` and `updated_at` describe the latest
/// status byte received from the Pico.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HpsdrTunerStatus {
    /// The IO board itself answered its version probe, independently of
    /// whether a tuner is attached to it.
    pub io_board_present: bool,
    pub present: Option<bool>,
    pub raw_status: Option<u8>,
    pub updated_at: Option<Instant>,
}

/// Everything a protocol thread needs: the socket, the radio address, the
/// rates, the TX ring and the control channel. The RX rings arrive per DDC
/// with [`Ctrl::Attach`] — streams come and go while the connection runs.
pub(crate) struct ThreadCtx {
    pub socket: UdpSocket,
    pub radio: IpAddr,
    /// Epoch for every stream's liveness clock.
    pub opened_at: Instant,
    /// This connection's ownership ticket (see [`owns_connection`]).
    pub conn_id: u64,
    /// Board name from discovery — decides which board-specific registers the
    /// Protocol 1 thread is allowed to write.
    pub board: String,
    pub rate_hz: f64,
    /// Initial front-end LNA gain (dB) for boards that have one.
    pub lna_gain_db: f64,
    /// How the seven open-collector outputs are driven: a preset's convention
    /// or the operator's own per-band table (see `HpsdrConfig::oc_plan`).
    pub oc: HpsdrOcPlan,
    /// Conjugate I/Q in both directions (see `HpsdrConfig::invert_spectrum`).
    pub invert_spectrum: bool,
    /// Switch on the Hermes-Lite's onboard PA (see `HpsdrConfig::pa_enable`).
    /// Ignored on boards that are not a Hermes-Lite.
    pub pa_enable: bool,
    /// Where an HL2IOBoard on the accessory bus takes its receive signal from
    /// (see `HpsdrConfig::io_rx_input`). Ignored when no such board answers.
    pub io_rx_input: HpsdrIoRxInput,
    /// The automatic overload-protection loop's settings — see [`AutoGain`].
    pub auto_gain: AutoGain,
    /// The front-end gain actually in force, in hundredths of a dB, so the
    /// automatic loop's moves reach [`HpsdrRx::lna_gain_db`] and the operator's
    /// gain rail follows them. Centi-dB for the reason
    /// [`ThreadCtx::temp_centi_c`] is: it is shared with the network thread
    /// through an atomic.
    pub lna_gain_centi_db: Arc<AtomicI32>,
    /// Set while the board is reporting its converter overflowing, held lit for
    /// [`OVERLOAD_HOLD`] after the last report — published for
    /// [`HpsdrRx::adc_overload`].
    pub adc_overload: Arc<AtomicBool>,
    /// The radio's own PTT line, published for [`HpsdrRx::radio_ptt`].
    pub radio_ptt: Arc<AtomicBool>,
    pub tuner_status: Arc<Mutex<HpsdrTunerStatus>>,
    /// The board's temperature in hundredths of a degree Celsius, published for
    /// [`HpsdrRx::pa_temp_c`]. [`TEMP_UNKNOWN`] until the board reports one —
    /// which most of them never do.
    pub temp_centi_c: Arc<AtomicI32>,
    pub fwd_power_raw: Arc<AtomicU16>,
    pub rev_power_raw: Arc<AtomicU16>,
    /// Highest raw forward detector count since the last meter read.
    pub fwd_power_peak_raw: Arc<AtomicU16>,
    /// Shared TX state: detector peaks are meaningful only while keyed.
    pub transmitting: Arc<AtomicBool>,
    pub tx: Consumer<f32>,
    pub ctrl: Receiver<Ctrl>,
}

/// What [`ThreadCtx::temp_centi_c`] holds before a board has reported a
/// temperature, and forever on the boards that have no sensor.
///
/// A sentinel rather than an `Option` because the value is shared with the
/// network thread through an atomic, and a temperature that is genuinely absent
/// has to be told apart from one that is genuinely 0 °C — a Hermes-Lite in a
/// cold shack in February reads exactly that.
pub const TEMP_UNKNOWN: i32 = i32::MIN;

/// Sentinel for HL2 forward/reverse ADC readings before the first report.
pub const POWER_UNKNOWN: u16 = u16::MAX;

/// Empirical HL2 coupler calibration determined against an external SWR meter.
/// Applied to |Gamma| = REV/FWD before converting to SWR.
const HL2_SWR_GAMMA_CAL: f32 = 1.23;

/// The SWR an HL2 reports once the reflected reading reaches the forward one:
/// the top of the range the SWR guard can be set to, so a pegged bridge trips
/// it at any limit. The same ceiling the Icom meter curve ends at.
const HL2_SWR_MAX: f32 = sdroxide_types::SWR_LIMIT_MAX;

/// What every stream of one connection shares. Dropping the last handle stops
/// the stream and shuts the network thread down.
struct DevInner {
    ctrl: Sender<Ctrl>,
    /// Cleared when the network thread exits (socket error, shutdown), so
    /// owners can tell a live connection from a dead one.
    alive: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
    /// Board name reported by discovery (or "HPSDR" if it did not answer).
    board: String,
    /// OpenHPSDR protocol in use (1 or 2).
    protocol: u8,
    /// Actual RX sample rate in Hz.
    sample_rate_hz: f64,
    /// Actual TX I/Q rate in Hz.
    tx_rate_hz: f64,
    /// Front-end LNA gain in dB currently commanded (Hermes-Lite 2 only).
    /// Interior-mutable: it is set through shared stream handles.
    /// The front-end gain in force, in hundredths of a dB. Shared with the
    /// network thread, which is the other thing that moves it — the automatic
    /// overload loop.
    lna_gain_centi_db: Arc<AtomicI32>,
    /// The board's own converter-overflow flag, held lit briefly after each
    /// report. Shared with the network thread, which is what sets it.
    adc_overload: Arc<AtomicBool>,
    /// Epoch for every stream's liveness clock (see [`HpsdrRx::silent_for`]).
    opened_at: Instant,
    /// Set while keyed. A half-duplex board can legitimately stop sending I/Q
    /// for the length of an over (an FT8 burst is 12.6 s), which must not be
    /// read as a dead link.
    transmitting: Arc<AtomicBool>,
    /// The state of the radio's own PTT line — a foot switch, a mic button, or
    /// whatever else is wired to the board's PTT input — as the network thread
    /// last saw it reported. A *level*, so a poll can never miss an edge by
    /// arriving late.
    radio_ptt: Arc<AtomicBool>,
    /// The board's own temperature, hundredths of a degree — see
    /// [`TEMP_UNKNOWN`].
    temp_centi_c: Arc<AtomicI32>,
    fwd_power_raw: Arc<AtomicU16>,
    rev_power_raw: Arc<AtomicU16>,
    fwd_power_peak_raw: Arc<AtomicU16>,
    /// The TX ring's feed end, claimable exactly once — by DDC 0's stream.
    tx_endpoint: Mutex<Option<Producer<f32>>>,
    /// Which DDCs have a live [`HpsdrRx`], so one cannot be vended twice: two
    /// engines draining one ring would each get half the samples.
    attached: Mutex<std::collections::HashSet<u8>>,
    tuner_status: Arc<Mutex<HpsdrTunerStatus>>,
}

impl Drop for DevInner {
    fn drop(&mut self) {
        let _ = self.ctrl.send(Ctrl::Shutdown);
        if let Some(j) = self.join.lock().expect("join lock").take() {
            let _ = j.join();
        }
    }
}

/// A live connection to an HPSDR radio, shared by every DDC stream on it.
/// Cheap to clone; the connection stops when the last clone (and every
/// [`HpsdrRx`]) is gone.
#[derive(Clone)]
pub struct HpsdrBoard {
    inner: Arc<DevInner>,
}

impl HpsdrBoard {
    /// Open a connection to `ip`, auto-detecting the protocol from a discovery
    /// probe (both P1 and P2 requests are sent) and starting the board at
    /// `sample_rate_hz`. No streams yet — each DDC's starts when
    /// [`HpsdrBoard::rx`] vends it. A manual IP that does not answer the
    /// probe is still tried as Protocol 2. `lna_gain_db` is the initial
    /// front-end gain for boards that have a settable one (see
    /// [`board_has_lna_gain`]); it is ignored on boards that do not.
    pub fn open(
        ip: Ipv4Addr,
        sample_rate_hz: f64,
        lna_gain_db: f64,
        oc: HpsdrOcPlan,
        invert_spectrum: bool,
        pa_enable: bool,
        io_rx_input: HpsdrIoRxInput,
        auto_gain: AutoGain,
    ) -> Result<HpsdrBoard, HpsdrError> {
        tracing::info!("HPSDR: opening {ip}, requested RX rate {sample_rate_hz:.0} Hz");
        // Some boards answer only a *broadcast* discovery request: an ANAN-10
        // and an ANAN-100D on Protocol 1 gateware were found as "P1" by
        // Settings → Discover yet never answered the directed probe, so the
        // open guessed Protocol 2 and got no I/Q (#744, #789). When the
        // directed probe is silent, broadcast and keep the answer from `ip`.
        let probed = discovery::probe(ip, Duration::from_millis(800)).or_else(|| {
            let ip_s = ip.to_string();
            let dev =
                discovery::discover(Duration::from_millis(800)).into_iter().find(|d| d.ip == ip_s);
            if dev.is_some() {
                tracing::info!(
                    "HPSDR: {ip} ignored the directed probe but answered a broadcast one"
                );
            }
            dev
        });
        let (board, protocol) = match probed {
            Some(dev) => {
                tracing::info!(
                    "HPSDR: {ip} answered probe: board \"{}\", Protocol {}, MAC {}, {}",
                    dev.board,
                    dev.protocol,
                    dev.mac,
                    if dev.in_use { "IN USE" } else { "idle" }
                );
                remember_probe(ip, &dev.board, dev.protocol);
                (dev.board, dev.protocol)
            }
            // A silent probe does not mean "Protocol 2". The usual cause is a
            // reopen while the previous handle is still streaming: the board
            // answers discovery to whichever socket last spoke to it, and a
            // Protocol 1 thread talks to port 1024 several hundred times a
            // second, so the reply lands on the *old* socket and this probe
            // times out. Guessing Protocol 2 there starts the wrong framing
            // against a Protocol 1 board and the connection never produces I/Q.
            None => match recall_probe(ip) {
                Some((board, protocol)) => {
                    tracing::warn!(
                        "HPSDR: {ip} did not answer the discovery probe; reusing what it \
                         reported last time — board \"{board}\", Protocol {protocol}. This is \
                         normal when reconnecting while the previous connection is still \
                         streaming."
                    );
                    (board, protocol)
                }
                None => {
                    tracing::warn!(
                        "HPSDR: {ip} did not answer the discovery probe and has never answered \
                         one; assuming Protocol 2. If this board is a Hermes-Lite 2 or other \
                         Protocol 1 device, RX will not start — check the IP and that no other \
                         program holds the radio."
                    );
                    ("HPSDR".to_string(), 2)
                }
            },
        };

        let rate = clamp_rate(sample_rate_hz, protocol);
        if (rate - sample_rate_hz).abs() > 1.0 {
            tracing::info!(
                "HPSDR: requested {sample_rate_hz:.0} Hz rounded to nearest Protocol {protocol} \
                 rate {rate:.0} Hz"
            );
        }
        // The two protocols take TX I/Q at different rates, and neither of them
        // is the RX rate: Protocol 1's EP2 frames are fixed at 48 kHz, and
        // Protocol 2's DUC is fed at 192 kHz (issue #440).
        let tx_rate = tx_rate_for_protocol(protocol) as f64;
        let lna_gain_db = lna_gain_db.clamp(LNA_GAIN_MIN_DB, LNA_GAIN_MAX_DB);
        if board_has_lna_gain(&board) {
            tracing::info!("HPSDR: initial {LNA_GAIN_ELEMENT} gain {lna_gain_db:+.0} dB");
        }
        // State the sideband convention either way — it is the setting that
        // decides whether anything demodulates at all, so a log that goes quiet
        // about it is no help when a board turns out to want the other one.
        tracing::info!(
            "HPSDR: spectrum {} (I/Q {}conjugated, receive and transmit alike)",
            if invert_spectrum { "INVERTED" } else { "normal" },
            if invert_spectrum { "" } else { "not " },
        );
        if oc.drives_anything() {
            tracing::info!(
                "HPSDR: driving the open-collector outputs from {} — check nothing else \
                 (amplifier PTT, antenna relays) is wired to those pins",
                oc.describe()
            );
        }
        // The setting that decides whether a keyed Hermes-Lite makes any power
        // at all, so it is stated at every open rather than left to be inferred.
        if board_is_hermes_lite(&board) {
            if pa_enable {
                tracing::info!("HPSDR: onboard PA ENABLED — transmit goes out of the antenna jack");
            } else {
                tracing::info!(
                    "HPSDR: onboard PA DISABLED — transmit appears at the low-power RF1 output \
                     only and the T/R relay stays in receive, so the antenna jack makes no power. \
                     Turn the PA on in Settings → Device unless an external amplifier is driven \
                     from RF1."
                );
            }
        }

        let socket = receive_socket()?;
        socket.set_read_timeout(Some(Duration::from_millis(2)))?;
        tracing::debug!(
            "HPSDR: bound local UDP socket {}",
            socket.local_addr().map(|a| a.to_string()).unwrap_or_else(|_| "?".into())
        );

        // TX ring ~0.5 s at the TX rate; each DDC's RX ring is created when
        // its stream attaches.
        let tx_cap = ((tx_rate * 2.0 * 0.5) as usize).next_power_of_two().max(1 << 15);
        let (tx_prod, tx_cons) = RingBuffer::<f32>::new(tx_cap);
        tracing::debug!("HPSDR: TX ring {tx_cap} floats (~0.5 s @ {tx_rate:.0} Hz)");

        let (ctrl_tx, ctrl_rx) = crossbeam_channel::unbounded();
        let opened_at = Instant::now();
        // Take ownership of the radio before the thread starts. Whatever
        // connection was driving it is superseded from here, so when the engine
        // drops it a moment from now it will leave the stream alone.
        let conn_id = claim_connection(IpAddr::V4(ip));
        let radio_ptt = Arc::new(AtomicBool::new(false));
        let tuner_status = Arc::new(Mutex::new(HpsdrTunerStatus::default()));
        let temp_centi_c = Arc::new(AtomicI32::new(TEMP_UNKNOWN));
        let fwd_power_raw = Arc::new(AtomicU16::new(POWER_UNKNOWN));
        let rev_power_raw = Arc::new(AtomicU16::new(POWER_UNKNOWN));
        // Zero is the empty-window sentinel; valid detector readings are positive.
        let fwd_power_peak_raw = Arc::new(AtomicU16::new(0));
        let transmitting = Arc::new(AtomicBool::new(false));
        let lna_gain_centi_db = Arc::new(AtomicI32::new((lna_gain_db * 100.0) as i32));
        let adc_overload = Arc::new(AtomicBool::new(false));
        if auto_gain.enabled && board_has_lna_gain(&board) {
            tracing::info!(
                "HPSDR: automatic overload protection ON — {:+.0}…{:+.0} dB, {:.1} dB down every \
                 {} ms while the converter overflows and back up every {} ms once it stops",
                auto_gain.min_db,
                auto_gain.max_db,
                auto_gain.step_db,
                auto_gain.attack.as_millis(),
                auto_gain.decay.as_millis(),
            );
        }
        let ctx = ThreadCtx {
            socket,
            radio: IpAddr::V4(ip),
            opened_at,
            conn_id,
            board: board.clone(),
            rate_hz: rate,
            lna_gain_db,
            oc,
            invert_spectrum,
            pa_enable,
            io_rx_input,
            auto_gain,
            lna_gain_centi_db: Arc::clone(&lna_gain_centi_db),
            adc_overload: Arc::clone(&adc_overload),
            radio_ptt: Arc::clone(&radio_ptt),
            temp_centi_c: Arc::clone(&temp_centi_c),
            fwd_power_raw: Arc::clone(&fwd_power_raw),
            rev_power_raw: Arc::clone(&rev_power_raw),
            fwd_power_peak_raw: Arc::clone(&fwd_power_peak_raw),
            transmitting: Arc::clone(&transmitting),
            tuner_status: Arc::clone(&tuner_status),
            tx: tx_cons,
            ctrl: ctrl_rx,
        };
        tracing::info!(
            "HPSDR: starting Protocol {protocol} network thread to {ip} \
             (board \"{board}\", RX {rate:.0} Hz, TX {tx_rate:.0} Hz)"
        );
        let alive = Arc::new(AtomicBool::new(true));
        let thread_alive = Arc::clone(&alive);
        let join = std::thread::Builder::new()
            .name("sdroxide-hpsdr".into())
            .spawn(move || {
                match protocol {
                    1 => protocol1::run(ctx),
                    _ => protocol2::run(ctx),
                }
                thread_alive.store(false, Ordering::Relaxed);
            })
            .map_err(|e| HpsdrError::Msg(format!("spawn network thread: {e}")))?;

        Ok(HpsdrBoard {
            inner: Arc::new(DevInner {
                ctrl: ctrl_tx,
                alive,
                join: Mutex::new(Some(join)),
                board,
                protocol,
                sample_rate_hz: rate,
                tx_rate_hz: tx_rate,
                lna_gain_centi_db,
                adc_overload,
                opened_at,
                transmitting,
                radio_ptt,
                temp_centi_c,
                fwd_power_raw,
                rev_power_raw,
                fwd_power_peak_raw,
                tuner_status,
                tx_endpoint: Mutex::new(Some(tx_prod)),
                attached: Mutex::new(std::collections::HashSet::new()),
            }),
        })
    }

    /// Whether the network thread is still running. It stops on a socket error
    /// or shutdown, at which point this connection is dead and only a fresh
    /// [`HpsdrBoard::open`] revives it.
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::Relaxed)
    }

    /// Board name reported by discovery (or "HPSDR" if it did not answer).
    pub fn board(&self) -> &str {
        &self.inner.board
    }

    /// The board's own temperature in degrees Celsius, where it reports one.
    ///
    /// A Hermes-Lite 2 does, on the analogue input its status frames carry;
    /// nothing else in the HPSDR family that this driver has met reports a
    /// temperature at all, so `None` is the ordinary answer. See
    /// `protocol1::hl2_temperature_c` for what the sensor actually measures.
    pub fn pa_temp_c(&self) -> Option<f32> {
        match self.inner.temp_centi_c.load(Ordering::Relaxed) {
            TEMP_UNKNOWN => None,
            centi => Some(centi as f32 / 100.0),
        }
    }

    /// OpenHPSDR protocol in use (1 or 2).
    pub fn protocol(&self) -> u8 {
        self.inner.protocol
    }

    /// Actual RX sample rate in Hz.
    pub fn sample_rate_hz(&self) -> f64 {
        self.inner.sample_rate_hz
    }

    /// The rate this board drains transmit I/Q at — 48 kHz on Protocol 1,
    /// 192 kHz on Protocol 2 (see [`TX_RATE_HZ_P2`]). Not the receive rate, and
    /// not the same on the two protocols, so anything that has to line the two
    /// streams up asks rather than assuming.
    pub fn tx_rate_hz(&self) -> f64 {
        self.inner.tx_rate_hz
    }

    /// How many DDCs this connection can serve: the Protocol 2 framing's
    /// eight, or Protocol 1's one (its frame layout carries a single receiver
    /// here).
    pub fn ddc_count(&self) -> u8 {
        match self.inner.protocol {
            2 => protocol2::MAX_DDCS,
            _ => 1,
        }
    }

    /// Whether this board has a front-end gain this crate can command.
    pub fn has_lna_gain(&self) -> bool {
        board_has_lna_gain(&self.inner.board)
    }

    /// Whether the board has an onboard PA this crate can switch: a
    /// Hermes-Lite 2.
    pub fn has_switchable_pa(&self) -> bool {
        board_is_hermes_lite(&self.inner.board)
    }

    /// Whether this board can have an N2ADR HL2IOBoard on it.
    pub fn has_io_board(&self) -> bool {
        board_has_io_board(&self.inner.board)
    }

    /// Attach DDC `ddc` and start its stream. Refused beyond
    /// [`HpsdrBoard::ddc_count`] — asking a Protocol 1 board for a second
    /// receiver — and for a DDC that already has a live stream: two engines
    /// draining one ring would each get half the samples.
    pub fn rx(&self, ddc: u8) -> Result<HpsdrRx, HpsdrError> {
        if ddc >= self.ddc_count() {
            return Err(HpsdrError::Msg(format!(
                "DDC {} does not exist: {} (Protocol {}) has {} receiver(s) here",
                ddc + 1,
                self.inner.board,
                self.inner.protocol,
                self.ddc_count()
            )));
        }
        {
            let mut attached = self.inner.attached.lock().expect("attached lock");
            if !attached.insert(ddc) {
                return Err(HpsdrError::Msg(format!(
                    "DDC {} is already running as another radio",
                    ddc + 1
                )));
            }
        }
        // RX ring ~0.5 s at the RX rate.
        let rx_cap =
            ((self.inner.sample_rate_hz * 2.0 * 0.5) as usize).next_power_of_two().max(1 << 16);
        let (ring_prod, ring_cons) = RingBuffer::<f32>::new(rx_cap);
        // The liveness clock starts at "data seen now": a stream attached to a
        // long-running connection must age from its attach, not from the
        // connection's epoch, or it would count as silent before its first
        // datagram had a chance to arrive.
        let last_rx_ms: RxClock =
            Arc::new(AtomicU64::new(self.inner.opened_at.elapsed().as_millis() as u64));
        // DDC 0's stream owns the transmitter; there is exactly one TX feed.
        let tx =
            if ddc == 0 { self.inner.tx_endpoint.lock().expect("tx lock").take() } else { None };
        let rx_paused = Arc::new(AtomicBool::new(false));
        let _ = self.inner.ctrl.send(Ctrl::Attach {
            ddc,
            ring: ring_prod,
            last_rx_ms: last_rx_ms.clone(),
            rx_paused: Arc::clone(&rx_paused),
        });
        Ok(HpsdrRx {
            dev: Arc::clone(&self.inner),
            ddc,
            ring: ring_cons,
            tx,
            last_rx_ms,
            rx_paused,
        })
    }
}

/// One DDC's stream on a shared [`HpsdrDevice`]: its IQ ring, its NCO, and —
/// on DDC 0 — the transmitter. Dropping it stops this stream; the connection
/// lives on for whoever else holds it.
pub struct HpsdrRx {
    dev: Arc<DevInner>,
    ddc: u8,
    ring: Consumer<f32>,
    /// TX I/Q into the network thread — DDC 0 only.
    tx: Option<Producer<f32>>,
    /// This stream's liveness clock (ms since the connection opened at the
    /// last datagram, stamped by the network thread).
    last_rx_ms: RxClock,
    /// See [`Ctrl::Attach::rx_paused`].
    rx_paused: Arc<AtomicBool>,
}

impl std::fmt::Debug for HpsdrRx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HpsdrRx")
            .field("ddc", &self.ddc)
            .field("board", &self.dev.board)
            .finish_non_exhaustive()
    }
}

impl Drop for HpsdrRx {
    fn drop(&mut self) {
        self.dev.attached.lock().expect("attached lock").remove(&self.ddc);
        // Hand the TX feed back so a rebuilt DDC-0 stream (Settings → Apply)
        // can claim it again on the same connection.
        if let Some(tx) = self.tx.take() {
            *self.dev.tx_endpoint.lock().expect("tx lock") = Some(tx);
        }
        let _ = self.dev.ctrl.send(Ctrl::Detach { ddc: self.ddc });
    }
}

/// Calculate Hermes-Lite 2 SWR from Protocol-1 detector ADC amplitudes.
///
/// `None` only with no forward drive to measure against. A reflected reading
/// at or above the forward one (after calibration) is the worst the bridge can
/// say, not an unreadable one: an open or a shorted feed reads exactly that,
/// and reporting nothing there left the SWR guard blind to the fault it exists
/// for. So it pegs at [`HL2_SWR_MAX`]. Nor are the two ever swapped: a
/// reflected reading larger than the forward one is a bad load, and reading
/// it the other way round made it a good one.
fn hl2_swr_from_raw(fwd: u16, rev: u16) -> Option<f32> {
    if fwd <= 6 {
        return None;
    }
    let gamma = (rev as f32 / fwd as f32) * HL2_SWR_GAMMA_CAL;
    if gamma >= 1.0 {
        return Some(HL2_SWR_MAX);
    }
    Some(((1.0 + gamma) / (1.0 - gamma)).min(HL2_SWR_MAX))
}

/// Log-detector SWR calibration from two measured load references:
/// D=1869.75 counts at 1.02:1 (matched 50-ohm load), and D=591 counts at
/// 2.0:1 (two 50-ohm loads in parallel). A straight-line fit in return loss is
/// RL(dB) = -4.5741 + D / 41.8658. The third load data set is deliberately not
/// used because its actual impedance was not confirmed.
const HL2_LOG_SWR_RL_OFFSET_DB: f32 = -4.5741;
const HL2_LOG_SWR_COUNTS_PER_DB: f32 = 41.8658;

/// Calculate SWR from the difference between logarithmic forward and reverse
/// detector readings. The native linear-bridge calculation is separate and
/// unchanged. This empirical two-point fit is provisional and is best supported
/// between the measured 1.02:1 and 2.0:1 references.
fn hl2_swr_from_log_detector(fwd: u16, rev: u16) -> Option<f32> {
    if fwd <= 6 {
        return None;
    }
    let difference = fwd as f32 - rev as f32;
    if difference <= 0.0 {
        return Some(HL2_SWR_MAX);
    }
    let return_loss_db = HL2_LOG_SWR_RL_OFFSET_DB + difference / HL2_LOG_SWR_COUNTS_PER_DB;
    let gamma = 10.0_f32.powf(-return_loss_db / 20.0);
    if gamma >= 1.0 {
        return Some(HL2_SWR_MAX);
    }
    Some(((1.0 + gamma) / (1.0 - gamma)).min(HL2_SWR_MAX))
}

impl HpsdrRx {
    /// Which DDC this stream is (0-based, as the wire counts them).
    pub fn ddc(&self) -> u8 {
        self.ddc
    }

    /// See [`HpsdrBoard::is_alive`].
    pub fn is_alive(&self) -> bool {
        self.dev.alive.load(Ordering::Relaxed)
    }

    pub fn sample_rate_hz(&self) -> f64 {
        self.dev.sample_rate_hz
    }

    /// See [`HpsdrBoard::tx_rate_hz`].
    pub fn tx_rate_hz(&self) -> f64 {
        self.dev.tx_rate_hz
    }

    /// Latest Hermes-Lite 2 forward/reverse detector readings from Protocol 1.
    /// These are raw ADC counts, not power values in watts.
    pub fn power_detector_readings(&self) -> Option<(u16, u16)> {
        if self.dev.protocol != 1 || !board_is_hermes_lite(&self.dev.board) {
            return None;
        }

        let fwd = self.dev.fwd_power_raw.load(Ordering::Relaxed);
        let rev = self.dev.rev_power_raw.load(Ordering::Relaxed);
        if fwd == POWER_UNKNOWN || rev == POWER_UNKNOWN {
            return None;
        }

        Some((fwd, rev))
    }

    /// Consume the highest raw forward-detector count since the previous call.
    /// This peak window is independent of the continuously smoothed reading
    /// used for SWR and diagnostics.
    pub fn take_power_detector_peak_reading(&self) -> Option<u16> {
        if self.dev.protocol != 1 || !board_is_hermes_lite(&self.dev.board) {
            return None;
        }
        let peak = self.dev.fwd_power_peak_raw.swap(0, Ordering::Relaxed);
        (peak > 0).then_some(peak)
    }

    /// Hermes-Lite 2 SWR from Protocol-1 forward/reverse detector readings.
    pub fn swr(&self) -> Option<f32> {
        let (fwd, rev) = self.power_detector_readings()?;
        hl2_swr_from_raw(fwd, rev)
    }

    /// SWR for an external logarithmic-detector bridge, calibrated from the
    /// differential ADC count. Native bridge callers continue to use swr().
    pub fn swr_log_detector(&self) -> Option<f32> {
        let (fwd, rev) = self.power_detector_readings()?;
        hl2_swr_from_log_detector(fwd, rev)
    }

    pub fn board(&self) -> &str {
        &self.dev.board
    }

    pub fn protocol(&self) -> u8 {
        self.dev.protocol
    }

    /// Retune this DDC's NCO.
    pub fn set_rx_freq(&self, hz: f64) {
        tracing::debug!("HPSDR: set DDC{} freq {hz:.0} Hz", self.ddc);
        let _ = self.dev.ctrl.send(Ctrl::RxFreq { ddc: self.ddc, hz });
    }

    /// Tell the accessory board's band decoder where the dial is, which is not
    /// where the radio is tuned when a transverter is in front of it. Only
    /// DDC 0 — the accessory board is the *board's*, not a stream's.
    pub fn set_band_dial(&self, hz: Option<f64>) {
        if self.ddc == 0 {
            let _ = self.dev.ctrl.send(Ctrl::BandDial(hz));
        }
    }

    /// Move the HL2IOBoard's receive input. Only DDC 0 — the accessory board
    /// is the *board's*, not a stream's.
    pub fn set_io_rx_input(&self, input: HpsdrIoRxInput) {
        if self.ddc == 0 {
            let _ = self.dev.ctrl.send(Ctrl::IoRxInput(input));
        }
    }

    /// Request an antenna tuner tune operation.
    ///
    /// The returned receiver reports whether the I2C write reached the Pico.
    /// It does not indicate that tuning has completed; Reg7 reports that separately.
    /// Protocol 1 accessory board only; only DDC 0 sends board-level commands.
    pub fn request_atu_tune(&self) -> Option<std::sync::mpsc::Receiver<HpsdrAtuCommandResult>> {
        if self.ddc != 0 {
            return None;
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.dev.ctrl.send(Ctrl::AtuTune(reply_tx)).ok()?;
        Some(reply_rx)
    }

    /// Request antenna tuner bypass. The returned result has the same meaning
    /// as request_atu_tune: it confirms the I2C write, not tune completion.
    pub fn request_atu_bypass(&self) -> Option<std::sync::mpsc::Receiver<HpsdrAtuCommandResult>> {
        if self.ddc != 0 {
            return None;
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.dev.ctrl.send(Ctrl::AtuBypass(reply_tx)).ok()?;
        Some(reply_rx)
    }

    /// Switch the Hermes-Lite 2's onboard PA. Only DDC 0 — the PA is the
    /// *board's* — and only on a Hermes-Lite; returns whether it applies.
    pub fn set_pa_enable(&self, on: bool) -> bool {
        if self.ddc != 0 || !board_is_hermes_lite(&self.dev.board) {
            return false;
        }
        let _ = self.dev.ctrl.send(Ctrl::PaEnable(on));
        true
    }

    /// Whether this board has a front-end gain this crate can command.
    pub fn has_lna_gain(&self) -> bool {
        board_has_lna_gain(&self.dev.board)
    }

    /// The front-end LNA gain currently commanded, in dB.
    pub fn lna_gain_db(&self) -> f64 {
        f64::from(self.dev.lna_gain_centi_db.load(Ordering::Relaxed)) / 100.0
    }

    /// Whether the board is reporting its converter overflowing right now.
    ///
    /// The board's own flag, not a measurement of the samples that reach us:
    /// what overflows is the wideband converter, and a DDC delivering 48 kHz
    /// out of the 38 MHz in front of it can hand over a stream with nothing
    /// clipped in it at all while the ADC is being hammered by a broadcaster
    /// three bands away. Held lit for [`OVERLOAD_HOLD`] after the last report
    /// so it can be seen. `None` on a board with no such flag.
    pub fn adc_overload(&self) -> Option<bool> {
        board_has_lna_gain(&self.dev.board).then(|| self.dev.adc_overload.load(Ordering::Relaxed))
    }

    /// Set the front-end LNA gain in dB. No-op on boards without one. The gain
    /// is the one analogue front end, shared by every DDC — any stream may set
    /// it, and all of them hear the result.
    pub fn set_lna_gain_db(&mut self, db: f64) {
        if !self.has_lna_gain() {
            return;
        }
        let db = db.clamp(LNA_GAIN_MIN_DB, LNA_GAIN_MAX_DB);
        self.dev.lna_gain_centi_db.store((db * 100.0) as i32, Ordering::Relaxed);
        tracing::debug!("HPSDR: set {LNA_GAIN_ELEMENT} gain {db:+.0} dB");
        let _ = self.dev.ctrl.send(Ctrl::RxGain(db));
    }

    /// Tell the board where this radio would transmit, while receiving.
    ///
    /// An amplifier, transverter or loop antenna on the accessory bus switches
    /// bands from this and has to be settled before any RF appears, so it
    /// cannot wait for [`Self::tx_begin`]. Belongs to the stream that owns the
    /// transmitter; there is only one, and only one transmit frequency.
    pub fn set_tx_freq(&self, hz: f64) {
        if self.tx.is_some() {
            let _ = self.dev.ctrl.send(Ctrl::TxFreq(hz));
        }
    }

    /// Begin transmitting at `tx_freq_hz`; returns the TX I/Q rate to feed
    /// [`Self::tx_write`]. The transmitter is DDC 0's — a no-op on any other
    /// stream, which the engine never asks anyway (their capabilities carry no
    /// TX).
    pub fn tx_begin(&self, tx_freq_hz: f64) -> f64 {
        if self.tx.is_some() {
            tracing::info!(
                "HPSDR: TX begin at {tx_freq_hz:.0} Hz ({:.0} Hz I/Q)",
                self.dev.tx_rate_hz
            );
            // Discard any receive-time peak accumulated before the TX edge.
            self.dev.fwd_power_peak_raw.swap(0, Ordering::Relaxed);
            self.dev.transmitting.store(true, Ordering::Relaxed);
            let _ = self.dev.ctrl.send(Ctrl::TxOn(tx_freq_hz));
        }
        self.dev.tx_rate_hz
    }

    /// The state of the radio's own PTT line — a foot switch, a mic button, or
    /// whatever is wired to the board's PTT input (a Hermes-Lite 2 reports the
    /// ring of its CN4 jack here). `true` is keyed.
    ///
    /// Answered as a level rather than an event, so a caller polling at its own
    /// pace cannot miss a press by asking at the wrong moment. Only the stream
    /// that owns the transmitter reports it: the board has one PTT input and
    /// one transmitter, and a second DDC's radio keying on it would put a
    /// receiver-only tab on the air.
    ///
    /// Protocol 1 only for now — nothing decodes the Protocol 2 status packets
    /// for it yet, so a P2 board always answers `false`.
    pub fn radio_ptt(&self) -> bool {
        self.tx.is_some() && self.dev.radio_ptt.load(Ordering::Relaxed)
    }

    /// The board's own temperature, where it reports one — see
    /// [`HpsdrBoard::pa_temp_c`].
    ///
    /// Answered on every stream, not only the one that owns the transmitter:
    /// the board has one temperature and every tab looking at it is looking at
    /// the same hardware getting hot.
    pub fn pa_temp_c(&self) -> Option<f32> {
        match self.dev.temp_centi_c.load(Ordering::Relaxed) {
            crate::net::TEMP_UNKNOWN => None,
            centi => Some(centi as f32 / 100.0),
        }
    }

    /// Stop transmitting.
    pub fn tx_end(&self) {
        if self.tx.is_some() {
            tracing::info!("HPSDR: TX end");
            self.dev.transmitting.store(false, Ordering::Relaxed);
            let _ = self.dev.ctrl.send(Ctrl::TxOff);
        }
    }

    /// Push interleaved I,Q TX samples (at the device's TX rate). Blocks
    /// briefly when the ring is full (pacing the caller); drops if the thread
    /// stalls, and drops silently on a stream that has no transmitter.
    ///
    /// Writes go in whole I/Q pairs, so the ring always holds an even number of
    /// floats. Giving up mid-pair would put every later sample one slot out of
    /// step — the network thread would read each Q as an I, transmitting the
    /// wrong sideband for the rest of the over.
    pub fn tx_write(&mut self, iq: &[f32]) {
        let Some(tx) = self.tx.as_mut() else { return };
        for pair in iq.chunks_exact(2) {
            let mut tries = 0u32;
            let mut chunk = loop {
                match tx.write_chunk(2) {
                    Ok(c) => break c,
                    Err(_) => {
                        if tries > 2000 {
                            return; // network thread stalled — drop rather than hang
                        }
                        tries += 1;
                        std::thread::sleep(Duration::from_micros(100));
                    }
                }
            };
            // The pair may straddle the ring's wrap point, so it arrives as two
            // slices; together they are always exactly the two slots.
            let (head, tail) = chunk.as_mut_slices();
            for (slot, &v) in head.iter_mut().chain(tail.iter_mut()).zip(pair) {
                *slot = v;
            }
            chunk.commit_all();
        }
    }

    /// How long this stream has gone without I/Q, measured from the last
    /// datagram the network thread decoded for this DDC or — if none arrived
    /// yet — from when the stream attached. A stream that never starts is the
    /// failure that matters most here (wrong protocol guessed, or the board
    /// still held by a previous connection), so it has to age just like one
    /// that stops. Always zero while transmitting.
    pub fn silent_for(&self) -> Duration {
        if self.dev.transmitting.load(Ordering::Relaxed) {
            return Duration::ZERO;
        }
        let since_open = self.dev.opened_at.elapsed();
        let last = Duration::from_millis(self.last_rx_ms.load(Ordering::Relaxed));
        since_open.saturating_sub(last)
    }

    /// Drain interleaved I,Q floats from the RX ring into `out`. Always returns
    /// an even count (never splits an I/Q pair, so the stream stays aligned).
    /// Returns 0 when no data is available yet.
    pub fn rx_read(&mut self, out: &mut [f32]) -> usize {
        let take = self.ring.slots().min(out.len()) & !1;
        let mut n = 0;
        while n < take {
            match self.ring.pop() {
                Ok(v) => {
                    out[n] = v;
                    n += 1;
                }
                Err(_) => break,
            }
        }
        n
    }

    /// Drop whatever the network thread queued in the RX ring. The radio
    /// keeps streaming I/Q for the whole over, so `rx_read` would otherwise
    /// replay a stale backlog after `tx_end`.
    pub fn discard_pending_rx(&mut self) {
        while self.ring.pop().is_ok() {}
    }

    /// Tell the network thread that the engine has stopped reading this stream
    /// for an over, and then that it has started again — see
    /// `IqSource::set_rx_paused`.
    ///
    /// Distinct from the board's own MOX, which the protocol threads already
    /// watch: that says *this* radio is transmitting, and covers the ordinary
    /// case where the DDC being keyed is the one being read. This covers the
    /// other one — an HPSDR receiver lent to a different rig as a panadapter,
    /// where nothing on this connection is keyed at all and the ring still goes
    /// unread for the length of somebody else's over.
    pub fn set_rx_paused(&self, paused: bool) {
        self.rx_paused.store(paused, Ordering::Relaxed);
    }
    /// Latest generic antenna tuner status reported by the accessory board.
    ///
    /// The returned snapshot is copied under a short-lived lock. Reading it
    /// does not block the protocol thread or initiate an I2C transaction.
    pub fn tuner_status(&self) -> HpsdrTunerStatus {
        *self.dev.tuner_status.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Round a requested rate to the nearest rate valid for the protocol.
fn clamp_rate(hz: f64, protocol: u8) -> f64 {
    sdroxide_types::HpsdrConfig::rates_for(protocol)
        .iter()
        .copied()
        .min_by(|a, b| (a - hz).abs().partial_cmp(&(b - hz).abs()).unwrap())
        .unwrap_or(1_536_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The IO board is a Hermes-Lite 2 accessory. Issue #518: a Hermes was
    /// told its IO board's receive input was set wrong, which is advice about
    /// a board it cannot have and a setting it is never offered.
    #[test]
    fn only_a_hermes_lite_can_have_an_io_board() {
        assert!(board_has_io_board("Hermes-Lite 2"));
        assert!(board_has_io_board("Hermes-Lite"));
        for other in [
            "Hermes (ANAN-10/10E/100/100B)",
            "Metis",
            "Angelia (ANAN-100D)",
            "Orion 2 (ANAN-7000/8000)",
            "Saturn (ANAN-G2)",
            "HPSDR",
        ] {
            assert!(!board_has_io_board(other), "{other} has no IO board to warn about");
        }
    }

    /// Fast attack, slow decay, and neither of them free-running. Issue #362.
    #[test]
    fn the_overload_loop_retreats_fast_and_returns_slowly() {
        let t0 = Instant::now();
        let mut a = AutoGain::new(true, 1.0, 100, 10_000, -12.0, 48.0);
        // Nothing has overloaded, so nothing moves — least of all upward: the
        // operator's gain is not the loop's to raise on its own.
        assert_eq!(a.step(20.0, false, t0), AutoGainStep::Hold);
        assert_eq!(a.step(20.0, false, t0 + Duration::from_secs(60)), AutoGainStep::Hold);

        // The board reports an overflow: down one step, immediately.
        a.observe(true, false, t0);
        assert_eq!(a.step(20.0, false, t0), AutoGainStep::Set(19.0));
        // ...and not again inside the attack interval, however many frames
        // carry the flag.
        a.observe(true, false, t0 + Duration::from_millis(10));
        assert_eq!(a.step(19.0, false, t0 + Duration::from_millis(10)), AutoGainStep::Hold);
        a.observe(true, false, t0 + Duration::from_millis(120));
        assert_eq!(a.step(19.0, false, t0 + Duration::from_millis(120)), AutoGainStep::Set(18.0));

        // The overflow stops. Nothing comes back for a whole decay interval —
        // that is the hysteresis, and it is what stops a marginal signal
        // walking the gain up and down across the threshold all evening.
        let clear = t0 + Duration::from_millis(120);
        assert_eq!(a.step(18.0, false, clear + Duration::from_secs(5)), AutoGainStep::Hold);
        assert_eq!(a.step(18.0, false, clear + Duration::from_secs(11)), AutoGainStep::Set(19.0));
        // One step per decay interval, not one per look.
        assert_eq!(a.step(19.0, false, clear + Duration::from_secs(12)), AutoGainStep::Hold);
        assert_eq!(a.step(19.0, false, clear + Duration::from_secs(22)), AutoGainStep::Set(20.0));
    }

    /// A board's own transmitter leaks into its receiver. Reading that as a
    /// receive overload would wind the gain down through every over and hand
    /// the operator a deaf receiver on unkey.
    #[test]
    fn transmitting_is_not_an_overload() {
        let t0 = Instant::now();
        let mut a = AutoGain::new(true, 1.0, 100, 10_000, -12.0, 48.0);
        a.observe(true, true, t0);
        assert_eq!(a.events, 0, "not even counted");
        assert_eq!(a.step(20.0, true, t0), AutoGainStep::Hold);
        assert_eq!(a.step(20.0, false, t0), AutoGainStep::Hold, "and nothing was recorded");
    }

    /// The loop stays inside the bounds it was given, and does nothing at all
    /// when it is switched off.
    #[test]
    fn the_loop_keeps_to_its_bounds_and_its_switch() {
        let t0 = Instant::now();
        let mut a = AutoGain::new(true, 6.0, 100, 10_000, 0.0, 24.0);
        a.observe(true, false, t0);
        // Clamped at the floor rather than stepping past it.
        assert_eq!(a.step(3.0, false, t0), AutoGainStep::Set(0.0));
        assert_eq!(a.step(0.0, false, t0 + Duration::from_secs(1)), AutoGainStep::Hold);
        // And at the ceiling on the way back.
        assert_eq!(a.step(20.0, false, t0 + Duration::from_secs(60)), AutoGainStep::Set(24.0));
        assert_eq!(a.step(24.0, false, t0 + Duration::from_secs(120)), AutoGainStep::Hold);

        // Bounds given the wrong way round are still bounds.
        let b = AutoGain::new(true, 1.0, 100, 10_000, 30.0, 6.0);
        assert_eq!((b.min_db, b.max_db), (6.0, 30.0));

        let mut off = AutoGain::new(false, 1.0, 100, 10_000, -12.0, 48.0);
        off.observe(true, false, t0);
        assert_eq!(off.events, 1, "the count is kept whether or not the loop acts on it");
        assert_eq!(off.step(20.0, false, t0), AutoGainStep::Hold);
    }

    /// The indicator has to outlast the frame that set it, or it is invisible
    /// in a stream arriving hundreds of times a second.
    #[test]
    fn the_overload_light_is_held_long_enough_to_see() {
        let t0 = Instant::now();
        let mut a = AutoGain::new(false, 1.0, 100, 10_000, -12.0, 48.0);
        assert!(!a.overloading(t0));
        a.observe(true, false, t0);
        assert!(a.overloading(t0 + Duration::from_millis(1)));
        assert!(a.overloading(t0 + OVERLOAD_HOLD - Duration::from_millis(1)));
        assert!(!a.overloading(t0 + OVERLOAD_HOLD));
    }

    #[test]
    fn lna_gain_wire_codes() {
        // The Hermes-Lite wire value is dB + 12, clamped to the 6-bit field.
        assert_eq!(lna_gain_code(-12.0), 0);
        assert_eq!(lna_gain_code(0.0), 12);
        assert_eq!(lna_gain_code(48.0), 60);
        assert_eq!(lna_gain_code(-100.0), 0);
        assert_eq!(lna_gain_code(100.0), 60);
        // Never overflows into the "field is valid" bit (0x40) above it.
        for db in [-12.0, -0.5, 20.0, 47.4, 48.0] {
            assert!(lna_gain_code(db) < 0x40, "{db} dB");
        }
    }

    #[test]
    fn only_hermes_lite_gets_the_gain_register() {
        assert!(board_has_lna_gain("Hermes-Lite 2"));
        assert!(!board_has_lna_gain("Hermes"));
        assert!(!board_has_lna_gain("Hermes2"));
        assert!(!board_has_lna_gain("Orion2"));
        assert!(!board_has_lna_gain("Saturn"));
    }

    #[test]
    fn sequence_gaps_are_counted_and_wrap_cleanly() {
        let mut s = SeqTracker::new();
        assert_eq!(s.observe(100), 0); // first datagram: nothing to compare
        assert_eq!(s.observe(101), 0);
        assert_eq!(s.observe(105), 3); // 102, 103, 104 never arrived
        assert_eq!(s.observe(106), 0);
        // Wrapping the counter is not a 4-billion-datagram gap.
        let mut s = SeqTracker::new();
        assert_eq!(s.observe(u32::MAX), 0);
        assert_eq!(s.observe(0), 0);
        // A datagram arriving late (or the radio restarting its count)
        // resynchronizes silently rather than reporting a nonsense gap.
        let mut s = SeqTracker::new();
        assert_eq!(s.observe(500), 0);
        assert_eq!(s.observe(400), 0);
        assert_eq!(s.observe(401), 0);
    }

    #[test]
    fn a_gap_is_filled_with_whole_pairs_of_silence() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(16);
        let mut stats = RxStats::new(1, 48_000.0);
        assert!(push_iq(&mut prod, &[1.0, 2.0], &mut stats, false));
        assert!(fill_gap(&mut prod, 4)); // two missing samples
        assert!(push_iq(&mut prod, &[3.0, 4.0], &mut stats, false));
        let got: Vec<f32> = std::iter::from_fn(|| cons.pop().ok()).collect();
        assert_eq!(got, vec![1.0, 2.0, 0.0, 0.0, 0.0, 0.0, 3.0, 4.0]);
        // An odd request never leaves I and Q out of step.
        assert!(fill_gap(&mut prod, 3));
        assert_eq!(std::iter::from_fn(|| cons.pop().ok()).count(), 2);
    }

    #[test]
    fn a_gap_that_does_not_fit_is_skipped_without_a_complaint() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(4);
        let stats = RxStats::new(1, 48_000.0);
        assert!(!fill_gap(&mut prod, 8));
        assert!(cons.pop().is_err(), "all or nothing");
        assert_eq!(stats.total_dropped, 0, "a fill is not an overrun");
    }

    #[test]
    fn the_clock_counts_lost_datagrams_as_time_that_passed() {
        let mut stats = RxStats::new(1, 48_000.0);
        for _ in 0..99 {
            stats.on_iq(126);
        }
        stats.on_lost(1);
        // 99 received + 1 lost = 100 datagrams of 126 samples.
        assert_eq!(stats.samples_elapsed(), 100 * 126);
        assert_eq!(stats.total_samples, 99 * 126);
        assert_eq!(stats.win_max_gap, 1);
    }

    #[test]
    fn thread_timing_keeps_the_worst_of_the_window() {
        let mut stats = RxStats::new(1, 48_000.0);
        assert_eq!(stats.timing_note(), "", "nothing recorded, nothing said");
        let t0 = Instant::now();
        stats.on_loop(t0);
        stats.on_loop(t0 + Duration::from_millis(3));
        stats.on_loop(t0 + Duration::from_millis(5));
        stats.on_ep2(Duration::from_millis(2), false);
        stats.on_ep2(Duration::from_millis(1), true);
        assert_eq!(stats.win_max_loop_gap, Duration::from_millis(3));
        assert_eq!(stats.win_max_ep2_late, Duration::from_millis(2));
        assert_eq!(stats.win_ep2_resyncs, 1);
        assert!(stats.timing_note().contains("1 EP2 resync"));
    }

    #[test]
    fn the_receive_thread_delivers_every_datagram_in_order_and_stops() {
        let rx_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = rx_socket.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let rx =
            spawn_receiver(rx_socket, stop.clone(), Duration::from_millis(20), "test-rx").unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let from = tx.local_addr().unwrap();
        for seq in 0u32..300 {
            let mut d = vec![0u8; 1032];
            d[4..8].copy_from_slice(&seq.to_be_bytes());
            tx.send_to(&d, addr).unwrap();
            if seq % 50 == 49 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        for want in 0u32..300 {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(RxMsg::Datagram(d, src)) => {
                    assert_eq!(d.len(), 1032);
                    assert_eq!(src, from, "the source port rides along");
                    assert_eq!(u32::from_be_bytes([d[4], d[5], d[6], d[7]]), want);
                }
                Ok(RxMsg::Failed(e)) => panic!("socket error: {e}"),
                Err(e) => panic!("datagram {want} never came: {e}"),
            }
        }
        // A quiet socket is not an error: the poll timeout just comes round.
        assert!(rx.recv_timeout(Duration::from_millis(80)).is_err());
        // And the thread ends once told to, which closes the channel.
        stop.store(true, Ordering::Relaxed);
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn ring_overflow_drops_whole_datagrams() {
        // A ring with room for exactly 4 floats (rtrb rounds up to the request).
        let (mut prod, mut cons) = RingBuffer::<f32>::new(4);
        let mut stats = RxStats::new(1, 384_000.0);
        assert!(push_iq(&mut prod, &[1.0, 2.0], &mut stats, false));
        assert!(push_iq(&mut prod, &[3.0, 4.0], &mut stats, false));
        // The third datagram cannot fit and is dropped whole, not truncated.
        assert!(!push_iq(&mut prod, &[5.0, 6.0], &mut stats, false));
        let got: Vec<f32> = std::iter::from_fn(|| cons.pop().ok()).collect();
        assert_eq!(got, vec![1.0, 2.0, 3.0, 4.0]);
        // Alignment survived: every I landed on an even index.
        assert_eq!(got.len() % 2, 0);
    }

    #[test]
    fn partial_datagrams_never_split_a_pair() {
        // Room for 4 floats, then a 6-float datagram: it must be dropped rather
        // than have 4 of its floats pushed, which would leave the ring one slot
        // out of step and swap I with Q for good.
        let (mut prod, mut cons) = RingBuffer::<f32>::new(4);
        let mut stats = RxStats::new(1, 384_000.0);
        assert!(!push_iq(&mut prod, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], &mut stats, false));
        assert!(cons.pop().is_err(), "nothing was pushed");
    }

    #[test]
    fn a_full_ring_while_keyed_is_not_counted_as_an_overrun() {
        // The engine stops reading its receiver for the length of an over, so
        // the ring fills and stays full until it unkeys. That is the normal
        // cost of transmitting, not a host that cannot keep up: it must not
        // reach the fault counters, which is what made a healthy station log a
        // warning per two seconds of transmit and a running total that only
        // measured how long the operator had been on the air.
        let (mut prod, mut cons) = RingBuffer::<f32>::new(4);
        let mut stats = RxStats::new(1, 384_000.0);
        assert!(push_iq(&mut prod, &[1.0, 2.0, 3.0, 4.0], &mut stats, true));
        assert!(!push_iq(&mut prod, &[5.0, 6.0], &mut stats, true));
        assert_eq!(stats.total_dropped, 0, "a keyed receiver reports no overruns");
        assert_eq!(stats.total_keyed, 1, "the discarded pair is accounted for as keyed");

        // Unkeyed, the very same full ring is a genuine overrun again.
        assert!(!push_iq(&mut prod, &[7.0, 8.0], &mut stats, false));
        assert_eq!(stats.total_dropped, 1);
        assert_eq!(stats.total_keyed, 1);

        // And a drained ring takes the next datagram, which is the signal that
        // the reader is back (see the callers' `tx_backlog`).
        while cons.pop().is_ok() {}
        assert!(push_iq(&mut prod, &[9.0, 10.0], &mut stats, false));
    }

    #[test]
    fn tx_ring_stays_pair_aligned_when_it_wraps() {
        // Write and drain repeatedly so the pairs straddle the ring's wrap
        // point, which is where a two-slice chunk write could go wrong.
        let (mut prod, mut cons) = RingBuffer::<f32>::new(6);
        let mut next = 0.0f32;
        for _ in 0..10 {
            for _ in 0..2 {
                let mut chunk = prod.write_chunk(2).expect("room for one pair");
                let (head, tail) = chunk.as_mut_slices();
                for (slot, v) in head.iter_mut().chain(tail.iter_mut()).zip([next, next + 1.0]) {
                    *slot = v;
                }
                chunk.commit_all();
                next += 2.0;
            }
            // Drain the same way the network thread does: whole pairs only.
            while let Ok(pair) = cons.read_chunk(2) {
                let (a, b) = pair.as_slices();
                let got: Vec<f32> = a.iter().chain(b).copied().collect();
                assert_eq!(got.len(), 2);
                // I is always even, Q always odd: the pairing never slipped.
                assert_eq!(got[0] as i32 % 2, 0, "I at {got:?}");
                assert_eq!(got[1] as i32 % 2, 1, "Q at {got:?}");
                pair.commit_all();
            }
        }
    }

    #[test]
    fn only_the_newest_connection_may_stop_a_radio() {
        // Reproduces the Apply/reconnect ordering: the replacement connection
        // opens while the old one is still live, and only then is the old one
        // dropped. If the departing connection were allowed to send the stop
        // command it would switch the radio off underneath its successor —
        // which is what left the board dead until sdroxide was restarted.
        let radio: IpAddr = "192.0.2.53".parse().unwrap();
        let first = claim_connection(radio);
        assert!(owns_connection(radio, first), "the only connection owns the radio");

        let second = claim_connection(radio);
        assert_ne!(first, second, "each connection gets its own ticket");
        assert!(!owns_connection(radio, first), "the superseded connection must stay quiet");
        assert!(owns_connection(radio, second), "the replacement owns the radio");

        // A second radio is tracked independently, so reconnecting one does not
        // silence the other.
        let other: IpAddr = "192.0.2.54".parse().unwrap();
        let other_id = claim_connection(other);
        assert!(owns_connection(other, other_id));
        assert!(owns_connection(radio, second), "unrelated radio left alone");
        // An unknown ticket never owns anything.
        assert!(!owns_connection(radio, u64::MAX));
        assert!(!owns_connection("192.0.2.99".parse().unwrap(), second));
    }

    #[test]
    fn a_lost_probe_falls_back_to_what_the_board_said_before() {
        // Reconnecting while the previous stream is still running loses the
        // discovery reply, and guessing "Protocol 2" there drives a Hermes-Lite
        // with the wrong framing — the connection comes up and never produces
        // I/Q, which is what made Apply/reconnect need two presses.
        let ip: Ipv4Addr = "192.0.2.53".parse().unwrap();
        assert_eq!(recall_probe(ip), None, "nothing known about a board never probed");
        remember_probe(ip, "Hermes-Lite 2", 1);
        assert_eq!(recall_probe(ip), Some(("Hermes-Lite 2".to_string(), 1)));
        // A later probe that says something different wins.
        remember_probe(ip, "Saturn", 2);
        assert_eq!(recall_probe(ip), Some(("Saturn".to_string(), 2)));
        // Other radios are unaffected.
        assert_eq!(recall_probe("192.0.2.54".parse().unwrap()), None);
    }

    /// The two-ADC boards, matched on the *display* name discovery builds.
    /// The equality test this replaced (`"Saturn" | "Orion2"`) matched neither
    /// of them, so every ANAN-7000 and ANAN-G2 was told it had one Alex chain.
    #[test]
    fn the_two_adc_boards_are_recognised_by_the_name_discovery_gives_them() {
        assert!(board_is_orion2_class("Saturn (ANAN-G2)"));
        assert!(board_is_orion2_class("Orion 2 (ANAN-7000/8000)"));
        // Not the single-ADC Orion.
        assert!(!board_is_orion2_class("Orion (ANAN-200D)"));
        assert!(!board_is_orion2_class("Hermes (ANAN-10/10E/100/100B)"));
        assert!(!board_is_orion2_class("Hermes-Lite 2"));
        assert!(!board_is_orion2_class("HPSDR"));
    }

    /// Neither protocol transmits at the receive rate, and the two do not
    /// transmit at the same rate as each other (issue #440): Protocol 1's EP2
    /// stream is 48 kHz whatever the DDC is doing, and Protocol 2's DUC is fed
    /// at 192 kHz. Feeding a Protocol 2 board 48 kHz starves its transmit FIFO
    /// three samples in four — a clean carrier, unintelligible speech.
    #[test]
    fn each_protocol_transmits_at_its_own_rate() {
        assert_eq!(TX_RATE_HZ, 48_000);
        assert_eq!(TX_RATE_HZ_P2, 192_000);
        assert_eq!(tx_rate_for_protocol(1), 48_000);
        assert_eq!(tx_rate_for_protocol(2), 192_000);
    }
}

#[cfg(test)]
mod hl2_swr_regression_tests {
    use super::{HL2_SWR_MAX, hl2_swr_from_log_detector, hl2_swr_from_raw};

    #[test]
    fn known_hl2_reading_is_about_1_30_to_1() {
        let swr = hl2_swr_from_raw(1803, 192).expect("valid SWR");
        assert!((swr - 1.30).abs() < 0.01, "SWR was {swr}");
    }

    /// An open or a short reflects about what goes forward. That is the
    /// reading the SWR guard exists for, so it pegs the meter rather than
    /// reporting nothing — and a reflection larger than the forward reading is
    /// never read the other way round as a good match.
    #[test]
    fn a_reflection_at_or_above_forward_pegs_the_meter() {
        assert_eq!(hl2_swr_from_raw(192, 1803), Some(HL2_SWR_MAX));
        assert_eq!(hl2_swr_from_raw(1000, 1000), Some(HL2_SWR_MAX));
        // Past |Γ| = 1 after calibration, but short of rev = fwd.
        assert_eq!(hl2_swr_from_raw(1000, 850), Some(HL2_SWR_MAX));
    }

    /// More reflected power never reads as a better match.
    #[test]
    fn swr_rises_with_the_reflected_reading() {
        let mut last = 1.0f32;
        for rev in (0..=1200).step_by(10) {
            let swr = hl2_swr_from_raw(1000, rev).expect("driven");
            assert!(swr >= last, "rev {rev}: {swr} fell below {last}");
            last = swr;
        }
        assert_eq!(last, HL2_SWR_MAX);
    }

    #[test]
    fn logarithmic_detector_calibration_matches_the_two_reference_loads() {
        // Mean differential counts from the 50-ohm and parallel-25-ohm tests.
        let matched = hl2_swr_from_log_detector(2813, 943).expect("driven");
        let parallel_25_ohm = hl2_swr_from_log_detector(2564, 1973).expect("driven");
        assert!((matched - 1.02).abs() < 0.02, "matched-load SWR was {matched}");
        assert!(
            (parallel_25_ohm - 2.0).abs() < 0.02,
            "parallel-25-ohm-load SWR was {parallel_25_ohm}"
        );
    }

    #[test]
    fn logarithmic_detector_swr_rises_as_forward_reverse_difference_falls() {
        let mut last = 1.0_f32;
        for difference in (1..=2000).rev().step_by(10) {
            let swr = hl2_swr_from_log_detector(3000, 3000 - difference).expect("driven");
            assert!(swr >= last, "difference {difference}: {swr} fell below {last}");
            last = swr;
        }
        assert_eq!(hl2_swr_from_log_detector(1000, 1000), Some(HL2_SWR_MAX));
        assert_eq!(hl2_swr_from_log_detector(1000, 1001), Some(HL2_SWR_MAX));
    }

    #[test]
    fn logarithmic_detector_no_forward_drive_has_no_meaningful_swr() {
        assert_eq!(hl2_swr_from_log_detector(0, 0), None);
        assert_eq!(hl2_swr_from_log_detector(6, 0), None);
    }

    #[test]
    fn no_forward_drive_has_no_meaningful_swr() {
        assert_eq!(hl2_swr_from_raw(0, 0), None);
        assert_eq!(hl2_swr_from_raw(6, 0), None);
    }

    /// The receive buffer is the one number that decides how long a stall the radio
    /// can survive, and it is the OS's decision, not ours.
    ///
    /// Asserted as a comparison rather than against a size: the kernel doubles the
    /// request and then caps it at `net.core.rmem_max`, which differs per machine,
    /// so an absolute floor would be a test of the machine rather than of this
    /// code. What is ours to get right is that asking for a larger buffer never
    /// yields a smaller one than a plain bind, and that the socket still binds.
    #[test]
    fn the_receive_socket_asks_for_more_room_than_a_plain_bind() {
        let plain = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let plain_size = socket2::SockRef::from(&plain).recv_buffer_size().unwrap();
        drop(plain);

        let socket = super::receive_socket().expect("a local UDP socket");
        assert!(socket.local_addr().is_ok(), "the socket is bound");
        let size = socket2::SockRef::from(&socket).recv_buffer_size().unwrap();
        assert!(
            size >= plain_size,
            "the receive buffer ({size}) is smaller than a plain bind's ({plain_size})"
        );
    }
}
