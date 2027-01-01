//! The single remote WebSocket session: Hello handshake, sign-in, codec
//! negotiation, three-lane sender, and the command/mic receive loop.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tracing::{info, warn};

use sdroxide_proto::{AudioCaps, AudioCodec, ClientMsg, PROTO_VERSION, ServerMsg, decode, encode};
use sdroxide_types::Command;

use crate::auth;
use crate::{SessionTx, Shared, Station};

/// `/ws` — the station's first radio, which is the whole of what a station
/// with one radio has. Every client that predates the roster arrives here, so
/// this address must never mean anything else.
pub async fn ws_route(
    State(station): State<Arc<Station>>,
    headers: axum::http::HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Some(no) = auth::refuse_foreign_page(&headers, &station.auth) {
        return no;
    }
    let shared = station.first();
    let signed = crate::session_cookie::from_headers(&headers, &station.auth);
    upgrade.on_upgrade(move |socket| session(socket, shared, station, signed))
}

/// `/ws/<id>` — one named radio out of the station's roster. Unknown ids are
/// refused rather than rounded to a neighbour: a client that asked for the
/// Pluto and silently got the RTL-SDR would be operating the wrong radio.
pub async fn ws_route_for(
    State(station): State<Arc<Station>>,
    Path(id): Path<u32>,
    headers: axum::http::HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Some(no) = auth::refuse_foreign_page(&headers, &station.auth) {
        return no;
    }
    let signed = crate::session_cookie::from_headers(&headers, &station.auth);
    match station.radio(id) {
        Some(shared) => upgrade.on_upgrade(move |socket| session(socket, shared, station, signed)),
        None => {
            let known: Vec<String> = station.list().iter().map(|r| r.id.to_string()).collect();
            (
                axum::http::StatusCode::NOT_FOUND,
                format!("this station has no radio {id}; it serves {}", known.join(", ")),
            )
                .into_response()
        }
    }
}

fn msg(m: &ServerMsg) -> Message {
    Message::Binary(encode(m).expect("encode").into())
}

/// How long one write to the client may stay blocked before the session is
/// given up as dead.
///
/// A client that keeps its socket open but stops reading it (a browser tab
/// put to sleep, a laptop lid closed, a phone that dropped off Wi-Fi without
/// a FIN) still has its kernel acknowledging with a zero window, so the TCP
/// connection never errors and `send` just waits, forever. Meanwhile the
/// reliable lane fills to its 256 and the pump drops, and logs, every update
/// after that: tens of lines a second for as long as the tab sleeps. And the
/// single-client slot stays taken, so the operator's other device is told
/// Busy until the server restarts.
///
/// This is the allowance for an ordinary message: a meter, a state update, a
/// 1024-bin spectrum frame. A large one gets more, see [`send_timeout`].
/// Ending the session costs a client that wakes up little: it redials by
/// itself and is greeted with the whole cached state.
pub(crate) const SEND_TIMEOUT: Duration = Duration::from_secs(20);

/// The slowest link a large message is still allowed to cross, in bytes a
/// second: 8 KiB/s, 64 kbit/s. A picture (SSTV, WEFAX, RIFP, the picture
/// store's files) goes out as one message of up to several megabytes, and on
/// a slow link whose socket is already full of spectrum and audio, just
/// handing it to the kernel can take minutes. Without this a session that is
/// working would be cut off in the middle of a picture, and lose it.
const SLOWEST_LINK_BPS: u64 = 8 * 1024;

/// How long one message may take to write: [`SEND_TIMEOUT`], plus the time
/// its size needs at [`SLOWEST_LINK_BPS`].
fn send_timeout(m: &Message) -> Duration {
    let len = match m {
        Message::Binary(b) => b.len(),
        Message::Text(t) => t.len(),
        _ => 0,
    } as u64;
    SEND_TIMEOUT + Duration::from_secs(len / SLOWEST_LINK_BPS)
}

/// Writes one message to the client. `false` means the session is over:
/// either the socket failed, or the client has not taken this message within
/// [`send_timeout`].
async fn send_within<S>(ws_tx: &mut S, m: Message, radio: u32) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    let limit = send_timeout(&m);
    match tokio::time::timeout(limit, ws_tx.send(m)).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => false,
        Err(_) => {
            warn!(radio, "client has not read its socket for {limit:?}; ending the session");
            false
        }
    }
}

async fn session(
    mut socket: WebSocket,
    shared: Arc<Shared>,
    station: Arc<Station>,
    signed: Option<String>,
) {
    // Hello and the sign-in first, and only then the single-client slot. The
    // order matters: claiming the slot before knowing who this is would let
    // anyone who can open a socket lock the operator out of their own radio
    // without ever proving they may touch it.
    let Some(audio_caps) = handshake(&mut socket, &shared, signed).await else {
        let _ = socket.close().await;
        return;
    };

    // Single-client rule: the loser gets Busy and is closed immediately.
    if shared.busy.swap(true, Ordering::SeqCst) {
        let _ = socket.send(msg(&ServerMsg::Busy)).await;
        let _ = socket.close().await;
        return;
    }
    run_session(&mut socket, &shared, &station, audio_caps).await;

    // Cleanup — whatever happened, release the slot and drop the key.
    *shared.session.lock().unwrap() = None;
    shared.busy.store(false, Ordering::SeqCst);
    let _ = shared.cmd_tx.send(Command::SetPtt(false));
    let _ = shared.cmd_tx.send(Command::SetTune(false));
    // The CW straight key is a key of its own, held apart from PTT: a client
    // that went away with the Space bar down would otherwise leave the carrier
    // on until the keyer's hold cap ran out, half a minute later. Inert on
    // any radio that is not being hand-keyed.
    let _ = shared.cmd_tx.send(Command::CwKey(false));
    info!(radio = shared.id, "remote session ended");
}

/// `Hello`, then the sign-in challenge if this server has one. `None` means the
/// socket is finished with — the caller closes it and claims nothing.
///
/// The version check comes first so a client on the wrong protocol is told
/// exactly that, rather than being asked to sign in to a server it could not
/// have talked to anyway.
async fn handshake(
    socket: &mut WebSocket,
    shared: &Arc<Shared>,
    signed: Option<String>,
) -> Option<AudioCaps> {
    // --- Hello (5 s budget) -------------------------------------------
    let hello = tokio::time::timeout(Duration::from_secs(5), socket.recv()).await;
    let audio_caps = match hello {
        Ok(Some(Ok(Message::Binary(bytes)))) => match decode::<ClientMsg>(&bytes) {
            Ok(ClientMsg::Hello { proto, audio }) if proto == PROTO_VERSION => audio,
            Ok(ClientMsg::Hello { proto, .. }) => {
                let _ = socket
                    .send(msg(&ServerMsg::Error(format!(
                        "protocol mismatch: server {PROTO_VERSION}, client {proto}"
                    ))))
                    .await;
                return None;
            }
            _ => {
                let _ = socket.send(msg(&ServerMsg::Error("expected Hello".into()))).await;
                return None;
            }
        },
        _ => return None,
    };

    // --- Sign-in ------------------------------------------------------
    let signed_in = auth::challenge(
        socket,
        &shared.auth,
        auth::Frames {
            what: "/ws",
            required: encode(&ServerMsg::AuthRequired).expect("encode"),
            rejected: &|why| encode(&ServerMsg::AuthRejected(why.into())).expect("encode"),
            credentials: &|bytes| match decode::<ClientMsg>(bytes) {
                Ok(ClientMsg::Auth { username, password }) => Some((username, password)),
                _ => None,
            },
        },
        signed.is_some(),
    )
    .await;
    signed_in.then_some(audio_caps)
}

/// Tell the client that asked why a roster edit did not happen.
///
/// A notice rather than a [`ServerMsg::Error`]: the client reads `Error` as the
/// session being over, and a refused edit — the first radio, a name for a radio
/// that has just gone — leaves a perfectly good connection standing. Nothing is
/// sent when it worked: what happened is the new roster, which every session
/// has already been given.
fn report<T>(
    shared: &Shared,
    outcome: Result<Result<T, String>, tokio::task::JoinError>,
    what: &str,
) {
    let why = match outcome {
        Ok(Ok(_)) => return,
        Ok(Err(e)) => e,
        // The blocking task panicked or was cancelled. The client is still
        // owed an answer, or its button would simply have done nothing.
        Err(e) => format!("the station could not answer ({e})"),
    };
    warn!(radio = shared.id, "{what}: {why}");
    if let Some(s) = shared.session.lock().unwrap().as_ref() {
        let _ = s.reliable.try_send(ServerMsg::Notice(Some(format!("{what}: {why}"))));
    }
}

async fn run_session(
    socket: &mut WebSocket,
    shared: &Arc<Shared>,
    // The station this radio belongs to, for the roster it announces. Named
    // apart from the `station` below, which is the *config* of the station.
    roster: &Arc<Station>,
    audio_caps: AudioCaps,
) {
    let rx_codec =
        if audio_caps.opus_decode { AudioCodec::Opus48kMono } else { AudioCodec::Pcm16_48k };
    let tx_codec =
        if audio_caps.opus_encode { AudioCodec::Opus48kMono } else { AudioCodec::Pcm16_48k };

    let (
        caps,
        state,
        memories,
        mem_folders,
        scanner,
        digi,
        voice,
        images,
        notice,
        station,
        tle_subs,
        sat_track,
        radio,
        rds,
        ism_reports,
        tci_spots,
        freedv_stations,
        ism_status,
        adsb_status,
        vdl2_status,
        ais_status,
        sonde_status,
        hfdl_status,
        drm,
        hd,
        relay,
        amp,
        profiles,
    ) = {
        let latest = shared.latest.lock().unwrap();
        (
            latest.caps.clone(),
            latest.state.clone(),
            latest.memories.clone(),
            latest.mem_folders.clone(),
            latest.scanner.clone(),
            latest.digi.clone(),
            latest.voice.clone(),
            latest.images.clone(),
            latest.notice.clone(),
            latest.station.clone(),
            latest.tle_subs.clone(),
            latest.sat_track.clone(),
            latest.radio.clone(),
            latest.rds.clone(),
            latest.ism_reports.clone(),
            latest.tci_spots.clone(),
            latest.freedv_stations.clone(),
            latest.ism_status_replay(),
            latest.adsb_status.clone(),
            latest.vdl2_status.clone(),
            latest.ais_status.clone(),
            latest.sonde_status.clone(),
            latest.hfdl_status.clone(),
            latest.drm.clone(),
            latest.hd.clone(),
            latest.relay.clone(),
            latest.amp.clone(),
            latest.profiles.clone(),
        )
    };
    let ack = ServerMsg::HelloAck { proto: PROTO_VERSION, caps, state, rx_codec, tx_codec };
    if socket.send(msg(&ack)).await.is_err() {
        return;
    }
    // Which radio this is, and what else the station has. Straight after the
    // acknowledgement because a client that can hold several radios opens the
    // rest from it, and it should do that before the operator has finished
    // looking at the first one.
    let _ = socket
        .send(msg(&ServerMsg::Radios {
            me: shared.id,
            radios: roster.roster(),
            editable: roster.editable(),
        }))
        .await;
    let _ = socket.send(msg(&ServerMsg::Memories(memories))).await;
    let _ = socket.send(msg(&ServerMsg::MemoryFolders(mem_folders))).await;
    let _ = socket.send(msg(&ServerMsg::Scanner(scanner))).await;
    let _ = socket.send(msg(&ServerMsg::Profiles(profiles))).await;
    // The operator config, which the engine announced once at startup. Without
    // this replay the client's callsign and grid come up empty and greyed out.
    if let Some(d) = digi {
        let _ = socket.send(msg(&ServerMsg::Ft8Status(d))).await;
    }
    // Likewise the voice keyer's slots, announced once at engine start.
    if let Some(v) = voice {
        let _ = socket.send(msg(&ServerMsg::VoiceStatus(v))).await;
    }
    // The station the radio is sitting on, if it is a WFM broadcast carrying
    // RDS. A condition rather than an event: the name and programme type may
    // have arrived minutes ago and will not be sent again until they change.
    if let Some(d) = rds {
        let _ = socket.send(msg(&ServerMsg::Rds(d))).await;
    }
    // The DRM broadcast being decoded, for the same reason as the RDS station
    // above: sync and a service label are conditions, not events.
    if let Some(d) = drm {
        let _ = socket.send(msg(&ServerMsg::Drm(d))).await;
    }
    // The HD Radio broadcast being decoded, for the same reason again.
    if let Some(d) = hd {
        let _ = socket.send(msg(&ServerMsg::Hd(d))).await;
    }
    // The ISM device table and where the decoder is listening. Both are slow
    // conditions — see `Latest::ism_reports`.
    if let Some(st) = ism_status {
        let _ = socket.send(msg(&ServerMsg::IsmStatus(st))).await;
    }
    if !ism_reports.is_empty() {
        let _ = socket.send(msg(&ServerMsg::IsmReports(ism_reports))).await;
    }
    // The labels TCI clients placed, for the same reason.
    if !tci_spots.is_empty() {
        let _ = socket.send(msg(&ServerMsg::TciSpots(tci_spots))).await;
    }
    // And the FreeDV Reporter station list. An empty one too: a client that
    // reconnects may still show the old one.
    let _ = socket.send(msg(&ServerMsg::FreeDvStations(freedv_stations))).await;
    // The aircraft table, for the same reason: what is overhead is a condition.
    if let Some(st) = adsb_status {
        let _ = socket.send(msg(&ServerMsg::AdsbStatus(st))).await;
    }
    // ...and the VDL2 log, for the same reason: what has been said is a record,
    // not an event that has already happened to somebody else.
    if let Some(st) = vdl2_status {
        let _ = socket.send(msg(&ServerMsg::Vdl2Status(st))).await;
    }
    // ...and the vessel table, most of all: at three minutes between reports
    // from a ship at anchor, a client that had to wait for one would sit in
    // front of a blank chart long enough to conclude the decoder was broken.
    if let Some(st) = ais_status {
        let _ = socket.send(msg(&ServerMsg::AisStatus(st))).await;
    }
    // ...and the radiosondes heard, with their tracks: a sonde that has landed
    // sends nothing more, so a client attaching later would never see it.
    if let Some(st) = sonde_status {
        let _ = socket.send(msg(&ServerMsg::SondeStatus(st))).await;
    }
    // ...and the HFDL decoder's picture: whether it is running, the stations
    // and the aircraft heard. A squitter comes only every ~32 s, so without it
    // a client would read the panel as switched off.
    if let Some(st) = hfdl_status {
        let _ = socket.send(msg(&ServerMsg::HfdlStatus(st))).await;
    }
    // And the transmit-image presets, for the same reason. The received
    // galleries are not replayed: a panel lists its store when it opens, which
    // is both authoritative and the only view that can be paged.
    if let Some(p) = images {
        let _ = socket.send(msg(&ServerMsg::ImagePresets(p))).await;
    }
    // What the station is set up to do, announced at engine start like the
    // operator config. Without this replay the settings dialog here shows
    // defaults for every server-side tab — and applying them would write those
    // defaults over the operator's real configuration.
    if let Some(s) = station {
        let _ = socket.send(msg(&ServerMsg::StationConfig(crate::secrets::hide_station(s)))).await;
        let _ = socket.send(msg(&ServerMsg::TleSubStatus(tle_subs))).await;
    }
    // And which interface this machine has open, with every backend's settings.
    // Same reason again, and the same failure without it: the Radio tab would
    // come up on defaults, and the first thing touched there would write a
    // default sample rate and an empty device selection over the operator's.
    if let Some(r) = radio {
        let _ = socket.send(msg(&ServerMsg::RadioConfig(crate::secrets::hide_radio(r)))).await;
    }
    // The satellite lock is a condition too: a client attaching mid-pass has
    // to see it immediately, and must not offer to start one that is running.
    if sat_track.is_some() {
        let _ = socket.send(msg(&ServerMsg::SatTrack(sat_track))).await;
    }
    // And the T/R switch, for the strongest version of the same reason: a relay
    // that is not answering is the one standing condition here that a client
    // needs to know about *before* it touches the PTT button.
    if let Some(r) = relay {
        let _ = socket.send(msg(&ServerMsg::RelayStatus(r))).await;
    }
    if let Some(a) = amp {
        let _ = socket.send(msg(&ServerMsg::AmpStatus(a))).await;
    }
    // A standing condition rather than an event: whoever attaches next has to
    // know the radio is refusing tunes or reconnecting, not just whoever
    // happened to be connected when it started.
    if notice.is_some() {
        let _ = socket.send(msg(&ServerMsg::Notice(notice))).await;
    }
    info!(radio = shared.id, ?rx_codec, ?tx_codec, "remote client connected");

    // --- register lanes -----------------------------------------------
    let (rel_tx, mut rel_rx) = mpsc::channel::<ServerMsg>(256);
    let (aud_tx, mut aud_rx) = mpsc::channel::<ServerMsg>(crate::AUDIO_LANE_DEPTH);
    *shared.session.lock().unwrap() = Some(SessionTx { reliable: rel_tx, audio: aud_tx, rx_codec });

    let (mut ws_tx, mut ws_rx) = futures_util::StreamExt::split(socket);

    // Sender: audio first, then reliable, then latest spectrum.
    //
    // Audio leads because it is the only lane that cannot wait: it is 50
    // small packets a second at most, so it cannot starve the others, while a
    // burst on the reliable lane (up to 256 queued messages on connect or after
    // a decode run) used to be written out ahead of it and overflowed the
    // audio lane meanwhile -- holes in the sound with nothing wrong on the wire.
    let mut spectrum_rx = shared.spectrum_rx.clone();
    let mut wide_rx = shared.wide_spectrum_rx.clone();
    let sender = async {
        let mut last_spectrum_seq = 0u32;
        let mut last_wide_seq = 0u32;
        loop {
            tokio::select! {
                biased;
                m = aud_rx.recv() => {
                    let Some(m) = m else {
                        // Both lanes close together, when the session handle
                        // is dropped (a radio closed from a client does that
                        // right after queueing the roster that tells this one
                        // it is gone). This branch is polled first, so without
                        // this it would end the loop with that message still
                        // sitting in the reliable lane, and the client would
                        // never hear why it was let go.
                        while let Ok(m) = rel_rx.try_recv() {
                            if !send_within(&mut ws_tx, msg(&m), shared.id).await { break; }
                        }
                        break;
                    };
                    if !send_within(&mut ws_tx, msg(&m), shared.id).await { break; }
                }
                m = rel_rx.recv() => {
                    let Some(m) = m else { break };
                    if !send_within(&mut ws_tx, msg(&m), shared.id).await { break; }
                }
                changed = wide_rx.changed() => {
                    if changed.is_err() { break; }
                    let frame = wide_rx.borrow_and_update().clone();
                    if let Some(f) = frame {
                        if f.seq != last_wide_seq {
                            last_wide_seq = f.seq;
                            if !send_within(&mut ws_tx, msg(&ServerMsg::WideSpectrum(f)), shared.id).await { break; }
                        }
                    }
                }
                changed = spectrum_rx.changed() => {
                    if changed.is_err() { break; }
                    let frame = spectrum_rx.borrow_and_update().clone();
                    if let Some(f) = frame {
                        if f.seq != last_spectrum_seq {
                            last_spectrum_seq = f.seq;
                            if !send_within(&mut ws_tx, msg(&ServerMsg::Spectrum(f)), shared.id).await { break; }
                        }
                    }
                }
            }
        }
    };

    // Receiver: commands, mic frames, pings.
    let receiver = async {
        let mut opus_dec: Option<opus::Decoder> = None;
        let mut pcm = vec![0.0f32; 5760];
        while let Some(Ok(m)) = ws_rx.next().await {
            let Message::Binary(bytes) = m else {
                if matches!(m, Message::Close(_)) {
                    break;
                }
                continue;
            };
            match decode::<ClientMsg>(&bytes) {
                Ok(ClientMsg::Command(cmd)) => {
                    let (cmd, refused) = {
                        let latest = shared.latest.lock().unwrap();
                        crate::remote_policy::admit(cmd, &latest)
                    };
                    if let Some(cmd) = cmd {
                        let _ = shared.cmd_tx.send(cmd);
                    }
                    // To this client alone: it is the one that asked.
                    if let Some(why) = refused {
                        warn!(radio = shared.id, "remote command limited: {why}");
                        if let Some(s) = shared.session.lock().unwrap().as_ref() {
                            let _ = s.reliable.try_send(ServerMsg::Notice(Some(why)));
                        }
                    }
                }
                Ok(ClientMsg::MicFrame { payload, .. }) => {
                    let n = match tx_codec {
                        AudioCodec::Opus48kMono => {
                            let dec = opus_dec.get_or_insert_with(|| {
                                opus::Decoder::new(48_000, opus::Channels::Mono)
                                    .expect("opus decoder")
                            });
                            match dec.decode_float(&payload, &mut pcm, false) {
                                Ok(n) => n,
                                Err(e) => {
                                    warn!("opus decode: {e}");
                                    continue;
                                }
                            }
                        }
                        AudioCodec::Pcm16_48k => {
                            let mut n = 0;
                            for (i, c) in payload.chunks_exact(2).enumerate() {
                                if i >= pcm.len() {
                                    break;
                                }
                                pcm[i] = i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0;
                                n += 1;
                            }
                            n
                        }
                    };
                    let mut mic = shared.mic_tx.lock().unwrap();
                    for &s in &pcm[..n] {
                        if mic.push(s).is_err() {
                            break; // ring full — engine will catch up
                        }
                    }
                }
                // Not into the engine: a bus scan or a connection test blocks
                // for as long as the hardware takes, and the engine thread is
                // the one carrying the radio. Its own worker answers, in the
                // order these arrive — see `crate::probe`.
                Ok(ClientMsg::Probe(mut req)) => {
                    {
                        let latest = shared.latest.lock().unwrap();
                        crate::secrets::restore_probe(&mut req, latest.radio.as_deref());
                    }
                    crate::probe::ask(shared, req)
                }
                // The station's roster, not this radio's engine. Answered here
                // rather than forwarded: a command goes to *a* radio, and how
                // many radios there are belongs to the station.
                //
                // Awaited in the receive loop, so roster edits are taken one at
                // a time in the order they arrive — the same rule as probes,
                // and for a stronger reason: adding a radio starts an engine,
                // and two of them racing would both read the same `next_id`.
                Ok(ClientMsg::AddRadio { name }) => {
                    let station = roster.clone();
                    // On a blocking thread: it creates the radio's
                    // configuration scope and starts an engine, neither of
                    // which belongs on the socket task.
                    let done = tokio::task::spawn_blocking(move || station.add_radio(&name)).await;
                    report(shared, done, "adding a radio");
                }
                Ok(ClientMsg::RemoveRadio { id }) => {
                    let station = roster.clone();
                    let done = tokio::task::spawn_blocking(move || station.remove_radio(id)).await;
                    report(shared, done, "closing a radio");
                }
                Ok(ClientMsg::RenameRadio { id, name }) => {
                    let station = roster.clone();
                    let done =
                        tokio::task::spawn_blocking(move || station.rename_radio(id, &name)).await;
                    report(shared, done, "renaming a radio");
                }
                // Also the station's business, not this radio's engine: it is
                // the roster that says whether a radio has an interface at all.
                // Blocking for the same reason as the rest — it writes the
                // host's roster file.
                Ok(ClientMsg::SetRadioEnabled { id, on }) => {
                    let station = roster.clone();
                    let done =
                        tokio::task::spawn_blocking(move || station.set_radio_power(id, on)).await;
                    report(shared, done, "switching a radio");
                }
                Ok(ClientMsg::Ping(t)) => {
                    if let Some(s) = shared.session.lock().unwrap().as_ref() {
                        let _ = s.reliable.try_send(ServerMsg::Pong(t));
                    }
                }
                Ok(ClientMsg::Hello { .. }) => {} // ignore late Hello
                // Likewise a late `Auth`: this socket is already signed in, so
                // there is nothing to re-check, and running it through the gate
                // would let an established client lock everybody else's sign-in
                // out for three seconds at a time.
                Ok(ClientMsg::Auth { .. }) => {}
                Err(e) => warn!("bad client message: {e}"),
            }
        }
    };

    tokio::select! {
        _ = sender => {}
        _ = receiver => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// A socket whose peer has stopped reading: the write never completes and
    /// never fails, which is what a sleeping browser tab looks like from here.
    struct Stalled;

    impl futures_util::Sink<Message> for Stalled {
        type Error = ();
        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Pending
        }
        fn start_send(self: Pin<&mut Self>, _: Message) -> Result<(), ()> {
            Ok(())
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Pending
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Pending
        }
    }

    fn frame() -> Message {
        Message::Binary(vec![0u8; 16].into())
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_stops_reading_ends_the_session() {
        let start = tokio::time::Instant::now();
        assert!(!send_within(&mut Stalled, frame(), 1).await);
        assert_eq!(start.elapsed(), SEND_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_large_message_gets_time_for_a_slow_link() {
        // A 2 MB picture: 20 s plus 256 s at 64 kbit/s.
        let picture = Message::Binary(vec![0u8; 2 * 1024 * 1024].into());
        assert_eq!(send_timeout(&picture), Duration::from_secs(20 + 256));
        let start = tokio::time::Instant::now();
        assert!(!send_within(&mut Stalled, picture, 1).await);
        assert_eq!(start.elapsed(), Duration::from_secs(276));
        // ...while anything up to 8 KiB keeps the plain allowance.
        assert_eq!(send_timeout(&frame()), SEND_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_reads_keeps_it() {
        let mut sink = futures_util::sink::drain();
        let start = tokio::time::Instant::now();
        for _ in 0..100 {
            assert!(send_within(&mut sink, frame(), 1).await);
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_write_ends_it_at_once() {
        let mut sink = futures_util::sink::drain()
            .sink_map_err(|_| ())
            .with(|_: Message| futures_util::future::ready(Err::<Message, ()>(())));
        assert!(!send_within(&mut sink, frame(), 1).await);
    }
}
