//! How the console is reached: on the LAN ([`lan::Lan`]) or through PSN ([`psn::Psn`]). The
//! session picks one when it starts; everything that differs between the two is a method of
//! [`Reach`], and what they share (the session request and the ctrl config) is here.

use super::ctrl_io::CtrlIo;
use super::{Ctx, Fail, fatal, other, random, wait_unless_stopped};
use rp_proto::ctrl::{Ctrl, CtrlConfig};
use rp_proto::rpcrypt::RpCrypt;
use rp_proto::senkusha::SenkushaResult;
use rp_proto::session::{self, InitResult};
use rp_proto::stream::Codec;
use rp_proto::target::{Console, Target};
use std::net::{IpAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::time::Duration;

pub(crate) mod lan;
pub(crate) mod psn;

/// A logged-in control connection, ready for the stream.
pub(crate) struct Opened {
    /// What the console answered the session request as.
    pub(crate) target: Target,
    pub(crate) rpcrypt: RpCrypt,
    pub(crate) ctrl: Ctrl,
    pub(crate) io: Box<dyn CtrlIo>,
    /// The console asked for the passcode during login.
    pub(crate) asked: bool,
}

/// The path to the console.
pub(crate) trait Reach: Send {
    /// Readies the console (on the LAN: finds it, waking it if needed) and says which it is.
    /// Emits Connecting.
    fn find(&mut self, cx: &mut Ctx<'_>) -> Result<Console, Fail>;
    /// Session request and ctrl login, at `codec`.
    fn open(&mut self, cx: &mut Ctx<'_>, codec: Codec) -> Result<Opened, Fail>;
    /// The UDP socket the stream runs on, connected to the console.
    fn stream_socket(&mut self, host: IpAddr) -> Result<UdpSocket, Fail>;
    /// Whether the session may start another stream: a picture change, a step down or a
    /// reconnect. False, one attempt is the whole session.
    fn can_restart(&self) -> bool;
    /// What the stream assumes of a path the network probe did not measure.
    fn unmeasured(&self) -> SenkushaResult;
    /// The console is reachable without a VPN on the route, so one is worth naming.
    fn reachable_without_vpn(&self, host: IpAddr) -> bool;
}

/// The session request, sent again at the target the console names until it gives a nonce,
/// then the session cipher. `exchange` sends one request and reads the answer. An "in use"
/// answer is waited out up to `busy_retries` times.
pub(super) fn session_init(
    cx: &Ctx<'_>,
    rp_key: &[u8; 16],
    busy_retries: usize,
    busy_wait: Duration,
    mut exchange: impl FnMut(Target) -> Result<InitResult, Fail>,
) -> Result<(Target, RpCrypt), Fail> {
    let mut target = cx.console.newest_target();
    let mut nonce = None;
    let mut busy_left = busy_retries;
    let mut tries = 0;
    while tries < session::MAX_INIT_REQUESTS {
        if cx.inner.stop.load(Ordering::SeqCst) {
            return Err(Fail::Stopped);
        }
        tries += 1;
        match exchange(target)? {
            InitResult::Ok { nonce: n, .. } => {
                log!(cx.v, "session init ok (target {target:?})");
                nonce = Some(n);
                break;
            }
            InitResult::VersionMismatch { server_target } => target = server_target,
            // 403 0x80108b10 "in use": another Remote Play session is active.
            // (0x80108b13 is what a PS5 answers while its Pair Device / Link Device screen is
            // open; it is not mapped to Busy since closing that screen fixes it.)
            InitResult::Failed { reason: session::reason::IN_USE, .. } if busy_left > 0 => {
                busy_left -= 1;
                tries -= 1;
                log!(cx.v, "console busy (a session closing?); retrying");
                if !wait_unless_stopped(cx.inner, busy_wait) {
                    return Err(Fail::Stopped);
                }
            }
            InitResult::Failed { reason: session::reason::IN_USE, .. } => return Err(crate::SessionError::Busy.into()),
            InitResult::Failed { http_code, reason, .. } => {
                return Err(other(format!(
                    "session init failed: HTTP {http_code}, reason {reason:#010x} ({})",
                    session::reason_string(reason)
                )));
            }
        }
    }
    let nonce = nonce.ok_or_else(|| other("session init: too many version mismatches"))?;
    let rpcrypt = session::init_rpcrypt(target, &nonce, rp_key).map_err(|e| fatal(e.to_string()))?;
    Ok((target, rpcrypt))
}

/// The ctrl config of a session: DualSense mode always, as the stream handshake asks for it too.
pub(super) fn ctrl_config(target: Target, host: String, regist_key: [u8; 16], codec: Codec) -> Result<CtrlConfig, Fail> {
    Ok(CtrlConfig {
        target,
        host,
        regist_key,
        did: session::make_did(&random()?),
        codec,
        enable_dualsense: crate::stream::link::DUALSENSE,
        enable_keyboard: false,
    })
}
