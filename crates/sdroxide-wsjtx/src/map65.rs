//! **I/Q for MAP65 and QMAP**, in Linrad's "timf2" network format (issue #1065).
//!
//! MAP65 and QMAP decode every JT65 and Q65 signal in a wide slice of band at
//! once, which is what an EME station wants, and take that slice over UDP. The
//! datagram is Linrad's `NET_RX_STRUCT`: 24 bytes of header and 1392 of
//! samples, little-endian. Neither program reports anything it dislikes, so
//! what they expect is taken from their source (`soundin.cpp`, `recvpkt.f90`,
//! `symspec.f90`):
//!
//! * The rate is 96 kHz. It is not in the header.
//! * `userx_no` says how the samples are packed: -1 is one receive channel of
//!   32-bit floats, which spares weak noise the rounding to 16 bits.
//! * Their FFT runs with the opposite sign to everyone else's and its bin 0 is
//!   the *bottom* of the window, not the middle. So each sample goes out
//!   conjugated, and every other one negated, which is a shift by half the
//!   sample rate. Without the two the band is mirrored, and split at its edges.
//! * They time the signal by the arrival of the packets against their own
//!   clock; nothing reads `time` or `block_no`, but Linrad fills them, so they
//!   are filled here.
//!
//! NATIVE ONLY — it binds a UDP socket.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{SystemTime, UNIX_EPOCH};

use sdroxide_types::Map65Config;
use tracing::{debug, info};

/// The rate both programs assume.
pub const RATE_HZ: f64 = 96_000.0;

const HEADER: usize = 24;
/// Samples in a datagram: 1392 bytes of 8. Even, so the alternating sign
/// starts every datagram the same way and a lost one does not flip it.
const SAMPLES: usize = 174;
const PACKET: usize = HEADER + SAMPLES * 8;

/// A configured sender. Fire-and-forget, like [`crate::WsjtxUdp`].
pub struct Map65Udp {
    sock: UdpSocket,
    dest: SocketAddr,
    addr: String,
    packet: [u8; PACKET],
    /// Samples already in `packet`.
    filled: usize,
    block_no: u16,
    ptr: i32,
}

impl Map65Udp {
    /// Bind a socket and resolve the destination. Fails only on a bad address
    /// or an unusable local port.
    pub fn start(cfg: &Map65Config) -> Result<Self, String> {
        let addr = cfg.addr();
        let dest = addr
            .to_socket_addrs()
            .map_err(|e| format!("{addr}: {e}"))?
            .next()
            .ok_or_else(|| format!("{addr}: no address"))?;
        let sock = UdpSocket::bind(if dest.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })
            .map_err(|e| e.to_string())?;
        // Five hundred datagrams a second from the radio's own thread: one the
        // network has no room for is dropped, never waited on.
        sock.set_nonblocking(true).map_err(|e| e.to_string())?;
        if dest.is_ipv4() {
            let _ = sock.set_broadcast(true);
        }
        if dest.is_ipv4() && dest.ip().is_multicast() {
            let _ = sock.set_multicast_ttl_v4(2);
        }
        info!(dest = %addr, "MAP65 I/Q output started");
        Ok(Map65Udp { sock, dest, addr, packet: [0; PACKET], filled: 0, block_no: 0, ptr: 0 })
    }

    /// The destination this sender was built for, so the engine can tell a
    /// config change that needs a rebuild from one that doesn't.
    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// Forget a part-filled datagram: the next samples do not follow on from
    /// the last ones, or are centred somewhere else.
    pub fn restart(&mut self) {
        self.filled = 0;
    }

    /// Send `(i, q)` samples at [`RATE_HZ`], centred on `center_mhz`, scaled by
    /// `scale`. What does not fill a datagram waits for the next call.
    pub fn send(&mut self, iq: impl IntoIterator<Item = (f32, f32)>, center_mhz: f64, scale: f32) {
        for (i, q) in iq {
            let s = if self.filled.is_multiple_of(2) { scale } else { -scale };
            let at = HEADER + self.filled * 8;
            self.packet[at..at + 4].copy_from_slice(&(i * s).to_le_bytes());
            self.packet[at + 4..at + 8].copy_from_slice(&(-q * s).to_le_bytes());
            self.filled += 1;
            if self.filled == SAMPLES {
                self.flush(center_mhz);
            }
        }
    }

    fn flush(&mut self, center_mhz: f64) {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| (d.as_millis() % 86_400_000) as i32);
        let p = &mut self.packet;
        p[0..8].copy_from_slice(&center_mhz.to_le_bytes());
        p[8..12].copy_from_slice(&ms.to_le_bytes());
        p[12..16].copy_from_slice(&(RATE_HZ as f32).to_le_bytes());
        p[16..20].copy_from_slice(&self.ptr.to_le_bytes());
        p[20..22].copy_from_slice(&self.block_no.to_le_bytes());
        p[22] = (-1i8) as u8; // one channel, floats
        p[23] = 1;
        if let Err(e) = self.sock.send_to(&self.packet, self.dest) {
            debug!(dest = %self.addr, error = %e, "MAP65 I/Q send failed");
        }
        self.filled = 0;
        self.block_no = self.block_no.wrapping_add(1);
        self.ptr = self.ptr.wrapping_add(SAMPLES as i32) & i32::MAX;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;
    use std::time::Duration;

    fn pair() -> (UdpSocket, Map65Udp) {
        let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
        listener.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let port = listener.local_addr().unwrap().port();
        let tx = Map65Udp::start(&Map65Config { enabled: true, port, ..Default::default() });
        (listener, tx.unwrap())
    }

    #[test]
    fn the_header_is_linrads() {
        let (listener, mut tx) = pair();
        tx.send((0..SAMPLES * 2 + 10).map(|_| (0.5, 0.25)), 144.125, 32768.0);
        let mut b = [0u8; 2000];
        for block in 0..2u16 {
            assert_eq!(listener.recv(&mut b).unwrap(), 1416);
            assert_eq!(f64::from_le_bytes(b[0..8].try_into().unwrap()), 144.125);
            assert_eq!(u16::from_le_bytes(b[20..22].try_into().unwrap()), block);
            assert_eq!(b[22] as i8, -1);
            let f = |at: usize| f32::from_le_bytes(b[at..at + 4].try_into().unwrap());
            assert_eq!((f(24), f(28)), (16384.0, -8192.0));
            assert_eq!((f(32), f(36)), (-16384.0, 8192.0), "every other sample negated");
        }
        listener.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        assert!(listener.recv(&mut b).is_err(), "ten samples are not a datagram yet");
    }

    /// Read the datagrams back the way `recvpkt.f90` and `symspec.f90` do — an
    /// unscaled `e^(+j)` transform, bin 0 at the bottom of the window — and a
    /// tone has to be where it is on the air.
    #[test]
    fn a_tone_lands_where_map65_looks_for_it() {
        const N: usize = SAMPLES * 8;
        for bin_from_centre in [-400i32, -1, 0, 3, 250] {
            let (listener, mut tx) = pair();
            let w = TAU * bin_from_centre as f64 / N as f64;
            let tone = (0..N).map(|n| {
                let p = w * n as f64;
                (p.cos() as f32, p.sin() as f32)
            });
            tx.send(tone, 144.125, 1.0);

            let mut dd: Vec<(f64, f64)> = Vec::new();
            let mut b = [0u8; PACKET];
            while dd.len() < N {
                assert_eq!(listener.recv(&mut b).unwrap(), PACKET);
                for s in b[HEADER..].chunks_exact(8) {
                    dd.push((
                        f32::from_le_bytes(s[..4].try_into().unwrap()) as f64,
                        f32::from_le_bytes(s[4..].try_into().unwrap()) as f64,
                    ));
                }
            }
            let power = |k: usize| {
                let (mut re, mut im) = (0.0, 0.0);
                for (n, (x, y)) in dd.iter().enumerate() {
                    let (s, c) = (TAU * ((k * n) % N) as f64 / N as f64).sin_cos();
                    re += x * c - y * s;
                    im += x * s + y * c;
                }
                re * re + im * im
            };
            let peak = (0..N).max_by(|&a, &b| power(a).total_cmp(&power(b))).unwrap();
            assert_eq!(peak as i32 - (N / 2) as i32, bin_from_centre);
        }
    }
}
