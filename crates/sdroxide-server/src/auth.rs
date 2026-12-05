//! The sign-in gate every remote connection passes through.
//!
//! Two rules, and they are the whole design:
//!
//! * **One attempt at a time, server-wide.** Guessing a password is only
//!   practical if guesses can be made in parallel, so they cannot be: every
//!   attempt on every socket queues for the same turnstile. Whoever finds it
//!   occupied is told to come back rather than being parked on it, so the queue
//!   cannot be made to grow either.
//! * **A wrong answer shuts the door for [`LOCKOUT`].** The next attempt — from
//!   anyone — waits that long before it is judged. Combined with the first rule
//!   that caps the whole server at one guess every three seconds, which turns a
//!   dictionary run into a project measured in years and makes the wall-clock
//!   cost of a wrong guess enormously larger than any timing difference inside
//!   the comparison.
//!
//! The cost is deliberate and worth naming: while an attack is running, an
//! operator signing in legitimately waits their turn too. That is the trade a
//! shared lockout makes, and for a single-radio station it is the right way
//! round — a few seconds of delay against somebody else keying the transmitter.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use tokio::sync::Mutex;
use tokio::time::Instant;
use tracing::{info, warn};

use sdroxide_types::{AUTH_BUSY, AUTH_REFUSED, RemoteAccess};

use crate::AccessFn;

/// How long a wrong password shuts the door for.
const LOCKOUT: Duration = Duration::from_secs(3);

/// How long the operator has to get signed in, from the challenge to the last
/// attempt. Generous because a person is typing, quite possibly after going to
/// find a password manager; the turnstile is what limits guessing, not this.
const SIGN_IN_BUDGET: Duration = Duration::from_secs(300);

/// How many tries one socket gets before it is closed. Not the brute-force
/// defence — the turnstile is — but a socket that has sat here misspelling
/// things a dozen times is not going to succeed on the thirteenth, and it
/// stops a client that answers the challenge with garbage from doing so for
/// ever.
const MAX_ATTEMPTS: usize = 12;

/// Why a server reachable from the network turned a connection away when it
/// has no password to ask for.
const NO_PASSWORD_SET: &str =
    "this station listens on the network and has no remote-access password set";

/// Turn away a browser connection the station cannot tell from a foreign web
/// page, while it asks for no password. `None` lets it through.
///
/// With a password the sign-in is the protection — a page from elsewhere does
/// not have it, and the station's cookie is `SameSite=Strict` — so nothing is
/// checked here, and a reverse proxy that rewrites `Host` keeps working. Without
/// one the station listens on loopback only ([`crate::ServerError::OpenToNetwork`]),
/// but any page open in a browser on this machine can still dial
/// `ws://localhost:4950` and would be handed the radio, and the station's
/// configuration with it. So then the request must name loopback as its host —
/// a foreign name that resolves here is DNS rebinding — and a browser's `Origin`,
/// when there is one, must be a page served from loopback too. A native client
/// sends no `Origin` and is let through.
pub(crate) fn refuse_foreign_page(
    headers: &axum::http::HeaderMap,
    gate: &AuthGate,
) -> Option<axum::response::Response> {
    use axum::http::header::{HOST, ORIGIN};
    use axum::response::IntoResponse;
    if !gate.open_without_sign_in() {
        return None;
    }
    let text = |name| headers.get(name).map(|v| v.to_str().unwrap_or(""));
    let host_ok = text(HOST).is_none_or(sdroxide_types::is_loopback_host);
    let origin_ok = text(ORIGIN).is_none_or(sdroxide_types::is_loopback_origin);
    if host_ok && origin_ok {
        return None;
    }
    warn!(
        host = text(HOST).unwrap_or(""),
        origin = text(ORIGIN).unwrap_or(""),
        "refused a WebSocket from a page not served by this machine; the station has no \
         password, so only pages on loopback may connect"
    );
    Some(
        (
            axum::http::StatusCode::FORBIDDEN,
            "this station has no remote-access password, so it accepts browser connections \
             only from pages served by this machine",
        )
            .into_response(),
    )
}

/// What a check came back with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Ok,
    Wrong,
    /// Another attempt is being judged right now. Not a rejection — nothing was
    /// even compared — so it neither counts against the client nor extends the
    /// lockout.
    Busy,
}

/// The turnstile, plus how to find out what the server currently demands.
#[derive(Default)]
pub(crate) struct AuthGate {
    /// Consulted once per connection and again on each attempt, rather than
    /// read at startup: it is a file on this machine, and an operator who
    /// changes their password expects the change to hold without restarting
    /// the server and dropping whoever is on it.
    access: Option<AccessFn>,
    /// Whether the server listens beyond this machine. Such a server was
    /// refused at startup unless a password was set; this keeps it refusing
    /// if the password is taken away while it runs, since the credentials are
    /// re-read for every connection.
    reachable: bool,
    /// Both the "one at a time" lock and, inside it, the instant before which
    /// nothing may be judged. `None` means the door is open now.
    turnstile: Mutex<Option<Instant>>,
}

impl AuthGate {
    pub(crate) fn new(access: Option<AccessFn>, reachable: bool) -> Self {
        AuthGate { access, reachable, turnstile: Mutex::new(None) }
    }

    /// Whether a connection that has given no credentials may go on: only on a
    /// server that asks for none and cannot be reached from the network.
    pub(crate) fn open_without_sign_in(&self) -> bool {
        self.required().is_none() && !self.reachable
    }

    /// What this server demands right now, or `None` if it is open to anyone
    /// who can reach the port.
    pub(crate) fn required(&self) -> Option<RemoteAccess> {
        let want = (self.access.as_ref()?)();
        want.is_enforced().then_some(want)
    }

    /// Judge one attempt.
    pub(crate) async fn check(&self, username: &str, password: &str) -> Verdict {
        // `try_lock`, not `lock`: an occupied turnstile means somebody else is
        // mid-attempt, and the answer to that is "come back", not a queue an
        // attacker can lengthen at will with one socket per entry.
        let Ok(mut door) = self.turnstile.try_lock() else { return Verdict::Busy };
        // Serve out whatever is left of the last wrong answer's lockout before
        // judging this one, still holding the turnstile so nothing slips past
        // while we wait.
        if let Some(until) = *door {
            tokio::time::sleep_until(until).await;
        }
        // Re-read rather than reuse an earlier copy: the wait above may have
        // been three seconds long, and the operator may have spent them
        // changing the password.
        let Some(want) = self.required() else {
            return if self.reachable { Verdict::Wrong } else { Verdict::Ok };
        };
        if want.accepts(username, password) {
            *door = None;
            Verdict::Ok
        } else {
            *door = Some(Instant::now() + LOCKOUT);
            Verdict::Wrong
        }
    }
}

/// The frames one protocol uses to run a challenge.
///
/// `/ws` and `/solar-ws` speak different message sets but the same exchange, so
/// the loop below is written once and told how to say each thing.
pub(crate) struct Frames<'a> {
    /// Which endpoint this is, for the log.
    pub(crate) what: &'static str,
    /// The encoded "I need a username and password".
    pub(crate) required: Vec<u8>,
    /// Builds the encoded "not those, and here is why".
    pub(crate) rejected: &'a (dyn Fn(&str) -> Vec<u8> + Send + Sync),
    /// Pulls credentials out of a client frame, if that is what it is.
    pub(crate) credentials: &'a (dyn Fn(&[u8]) -> Option<(String, String)> + Send + Sync),
}

/// Run the challenge to a verdict.
///
/// Returns whether the socket may go on. The caller has already read `Hello`
/// and accepted its protocol version, so a client on the wrong protocol is told
/// *that* rather than being asked to sign in to a server it could not have
/// talked to anyway.
pub(crate) async fn challenge(
    socket: &mut WebSocket,
    gate: &AuthGate,
    frames: Frames<'_>,
    already: bool,
) -> bool {
    // A cookie the station itself signed, still inside its dwell and still
    // matching the password this server is configured with today. The sign-in
    // card on this connection is then not needed, and asking for it anyway
    // would be the bug the cookie exists to remove: a station of three radios
    // gives an answer here and then asks for the same answer on the next two.
    if already || gate.open_without_sign_in() {
        return true;
    }
    if gate.required().is_none() {
        // Reachable from the network, and the password has been removed since
        // startup. Nothing to sign in with, so nobody gets in.
        warn!(
            "{}: refused — this server listens on the network and no remote-access password \
             is set",
            frames.what
        );
        let _ = socket.send(Message::Binary((frames.rejected)(NO_PASSWORD_SET).into())).await;
        return false;
    }
    if socket.send(Message::Binary(frames.required.into())).await.is_err() {
        return false;
    }

    // Bounded two ways: `deadline` caps how long the socket may sit here at all,
    // and `attempts` caps how many guesses it gets within that. Keepalives count
    // against the first but not the second.
    let deadline = Instant::now() + SIGN_IN_BUDGET;
    let mut attempts = 0;
    while attempts < MAX_ATTEMPTS {
        let bytes = match tokio::time::timeout_at(deadline, socket.recv()).await {
            Ok(Some(Ok(Message::Binary(bytes)))) => bytes,
            // Keepalives. Worth handling here and not in the `Hello` read
            // above, because this socket may be open for minutes on end — a
            // person is typing, quite possibly after going to find a password
            // manager — which is exactly long enough for a browser, a proxy or
            // a load balancer to ping it. The transport answers them; all that
            // is needed here is not to mistake one for a failed sign-in.
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            // Timed out, closed, errored, or a text frame, which this protocol
            // never sends. Nothing here is worth answering.
            _ => return false,
        };
        attempts += 1;
        // Anything that is not an answer to the challenge is either a client
        // that does not know about it or one trying to walk around it, and
        // both get the same treatment: ignored, and charged an attempt.
        let Some((username, password)) = (frames.credentials)(&bytes) else {
            warn!("{}: expected sign-in credentials", frames.what);
            continue;
        };
        let why = match gate.check(&username, &password).await {
            Verdict::Ok => {
                info!("{}: signed in as {username:?}", frames.what);
                return true;
            }
            Verdict::Wrong => {
                // Deliberately the same message whether the username or the
                // password was wrong — see [`AUTH_REFUSED`].
                warn!("{}: sign-in refused for {username:?}", frames.what);
                AUTH_REFUSED
            }
            // Not a refusal, and the wording is a shared constant because the
            // client has to be able to tell it apart from one: an answer that
            // was never compared must not cost a remembered password, and a
            // tab nobody is looking at has to be free to offer it again.
            Verdict::Busy => AUTH_BUSY,
        };
        if socket.send(Message::Binary((frames.rejected)(why).into())).await.is_err() {
            return false;
        }
    }
    warn!("{}: too many sign-in attempts; closing", frames.what);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(user: &str, pass: &str) -> AuthGate {
        let want = RemoteAccess { username: user.into(), password: pass.into() };
        AuthGate::new(Some(Box::new(move || want.clone())), false)
    }

    /// A server told nothing, and a server told empty strings, are both open —
    /// which is what every installation that predates this feature is.
    #[tokio::test]
    async fn a_server_with_no_credentials_challenges_nobody() {
        assert!(AuthGate::default().required().is_none());
        assert!(gate("", "").required().is_none());
    }

    /// Open without a sign-in only where the network cannot reach it: a server
    /// on every interface whose password was removed while it ran lets nobody
    /// in, not everybody.
    #[tokio::test]
    async fn a_reachable_server_with_no_password_lets_nobody_in() {
        let local = AuthGate::new(Some(Box::new(RemoteAccess::default)), false);
        assert!(local.open_without_sign_in());
        assert_eq!(local.check("", "").await, Verdict::Ok);

        let reachable = AuthGate::new(Some(Box::new(RemoteAccess::default)), true);
        assert!(!reachable.open_without_sign_in());
        assert_eq!(reachable.check("", "").await, Verdict::Wrong);

        let protected = AuthGate::new(
            Some(Box::new(|| RemoteAccess { username: String::new(), password: "pw".into() })),
            true,
        );
        assert!(!protected.open_without_sign_in());
    }

    /// A station with no password takes browser connections only from pages
    /// on this machine; one with a password leaves that to the sign-in.
    #[test]
    fn a_page_from_elsewhere_is_refused_only_while_there_is_no_password() {
        use axum::http::{HeaderMap, HeaderValue};
        fn headers(host: Option<&'static str>, origin: Option<&'static str>) -> HeaderMap {
            let mut h = HeaderMap::new();
            if let Some(v) = host {
                h.insert("host", HeaderValue::from_static(v));
            }
            if let Some(v) = origin {
                h.insert("origin", HeaderValue::from_static(v));
            }
            h
        }
        let open = AuthGate::new(Some(Box::new(RemoteAccess::default)), false);
        let protected = gate("", "pw");

        for (host, origin) in [
            (Some("localhost:4950"), None),
            (Some("127.0.0.1:4950"), Some("http://127.0.0.1:4950")),
            (Some("[::1]:4950"), Some("http://localhost:4950")),
        ] {
            assert!(
                refuse_foreign_page(&headers(host, origin), &open).is_none(),
                "{host:?} {origin:?}"
            );
        }
        for (host, origin) in [
            // A drive-by: some site's page dialling the station on loopback.
            (Some("localhost:4950"), Some("https://evil.example")),
            (Some("127.0.0.1:4950"), Some("null")),
            // DNS rebinding: the page's own name, pointed at this machine.
            (Some("evil.example:4950"), Some("http://evil.example:4950")),
            (Some("evil.example:4950"), None),
        ] {
            let no = refuse_foreign_page(&headers(host, origin), &open);
            assert_eq!(
                no.map(|r| r.status()),
                Some(axum::http::StatusCode::FORBIDDEN),
                "{host:?} {origin:?}"
            );
            assert!(refuse_foreign_page(&headers(host, origin), &protected).is_none());
        }
    }

    #[tokio::test]
    async fn the_right_password_gets_in_and_the_wrong_one_does_not() {
        let g = gate("oe1test", "hunter2");
        assert!(g.required().is_some());
        assert_eq!(g.check("oe1test", "hunter2").await, Verdict::Ok);
        assert_eq!(g.check("oe1test", "wrong").await, Verdict::Wrong);
    }

    /// The lockout: after a wrong answer the *next* attempt — right or wrong,
    /// and from whoever — waits out the full three seconds before it is judged.
    #[tokio::test(start_paused = true)]
    async fn a_wrong_answer_shuts_the_door_for_three_seconds() {
        let g = gate("oe1test", "hunter2");
        assert_eq!(g.check("oe1test", "wrong").await, Verdict::Wrong);

        let started = Instant::now();
        assert_eq!(g.check("oe1test", "hunter2").await, Verdict::Ok);
        assert!(
            started.elapsed() >= LOCKOUT,
            "the next attempt was judged after {:?}, not the full lockout",
            started.elapsed()
        );

        // ...and a correct answer opens it again, so an operator who mistypes
        // once is not made to wait a second time.
        let started = Instant::now();
        assert_eq!(g.check("oe1test", "hunter2").await, Verdict::Ok);
        assert!(started.elapsed() < LOCKOUT);
    }

    /// The parallelism rule: while one attempt is being judged — which, after a
    /// wrong answer, takes three seconds — every other attempt is turned away
    /// rather than run alongside it or queued behind it.
    #[tokio::test(start_paused = true)]
    async fn attempts_cannot_be_run_side_by_side() {
        let g = std::sync::Arc::new(gate("oe1test", "hunter2"));
        assert_eq!(g.check("oe1test", "wrong").await, Verdict::Wrong);

        // One guesser sits in the lockout holding the turnstile...
        let held = std::sync::Arc::clone(&g);
        let slow = tokio::spawn(async move { held.check("oe1test", "guess-1").await });
        tokio::task::yield_now().await;

        // ...and everybody else is refused outright, having been compared
        // against nothing.
        for _ in 0..50 {
            assert_eq!(g.check("oe1test", "guess-n").await, Verdict::Busy);
        }
        assert_eq!(slow.await.unwrap(), Verdict::Wrong);
    }

    /// A password changed while the server is running applies to the next
    /// sign-in; nobody has to restart it and drop whoever is connected.
    #[tokio::test]
    async fn the_credentials_are_re_read_for_every_attempt() {
        let live = std::sync::Arc::new(std::sync::Mutex::new(RemoteAccess {
            username: "oe1test".into(),
            password: "hunter2".into(),
        }));
        let seen = std::sync::Arc::clone(&live);
        let g = AuthGate::new(Some(Box::new(move || seen.lock().unwrap().clone())), false);

        assert_eq!(g.check("oe1test", "hunter2").await, Verdict::Ok);
        live.lock().unwrap().password = "correct-horse".into();
        assert_eq!(g.check("oe1test", "correct-horse").await, Verdict::Ok);
        // And clearing it out reopens the server, without a restart.
        *live.lock().unwrap() = RemoteAccess::default();
        assert!(g.required().is_none());
    }
}
