//! The console's login passcode: asked for on the ctrl connection before the session id
//! (LOGIN_PIN_REQ), typed by a person, sent once as LOGIN_PIN_REP. Never logged, printed,
//! formatted into an error or stored; the bytes are zeroed when dropped.

use crate::lock;
use std::fmt;
use std::sync::Mutex;

/// Why [`crate::Session::submit_passcode`] refused a passcode. Neither text contains the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasscodeError {
    /// Not exactly four digits 0-9: ask the person again.
    Malformed,
    /// The console is not asking (any more), or the session has ended: stop asking.
    NotAsking,
}

impl fmt::Display for PasscodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PasscodeError::Malformed => "The passcode is 4 digits (0-9).",
            PasscodeError::NotAsking => "The console is not asking for a passcode.",
        })
    }
}

impl std::error::Error for PasscodeError {}

/// Digits in a PS5 login passcode (exactly `[0-9]{4}`).
pub(crate) const DIGITS: usize = 4;

/// Four ASCII digits, as sent on the wire.
pub(crate) struct Passcode([u8; DIGITS]);

impl Passcode {
    /// Exactly four ASCII digits; anything else is refused without echoing the input.
    pub(crate) fn parse(s: &str) -> Result<Self, PasscodeError> {
        let b = s.as_bytes();
        if b.len() != DIGITS || !b.iter().all(u8::is_ascii_digit) {
            return Err(PasscodeError::Malformed);
        }
        let mut p = [0u8; DIGITS];
        p.copy_from_slice(b);
        Ok(Self(p))
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for Passcode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Passcode(<redacted>)")
    }
}

impl Drop for Passcode {
    fn drop(&mut self) {
        self.0 = [0; DIGITS];
        std::hint::black_box(&self.0);
    }
}

/// Where the session thread and `Session::submit_passcode` meet.
#[derive(Debug, Default)]
pub(crate) enum Slot {
    /// The console is not asking.
    #[default]
    Idle,
    /// The console asked; waiting for the person.
    Wanted,
    /// Typed, not yet sent.
    Given(Passcode),
}

impl Slot {
    /// Accepts a passcode only while one is wanted.
    pub(crate) fn submit(&mut self, s: &str) -> Result<(), PasscodeError> {
        let p = Passcode::parse(s)?;
        match self {
            Slot::Wanted => {
                *self = Slot::Given(p);
                Ok(())
            }
            _ => Err(PasscodeError::NotAsking),
        }
    }

    /// The typed passcode, leaving the slot idle.
    pub(crate) fn take(&mut self) -> Option<Passcode> {
        match std::mem::take(self) {
            Slot::Given(p) => Some(p),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// The [`Slot`] as ctrl login and [`crate::Session::submit_passcode`] share it.
#[derive(Default)]
pub(crate) struct Exchange(Mutex<Slot>);

impl Exchange {
    /// See [`Slot::submit`].
    pub(crate) fn submit(&self, s: &str) -> Result<(), PasscodeError> {
        lock(&self.0).submit(s)
    }

    /// The console asked: the next [`Exchange::submit`] is accepted.
    pub(crate) fn ask(&self) {
        *lock(&self.0) = Slot::Wanted;
    }

    /// See [`Slot::take`].
    pub(crate) fn take(&self) -> Option<Passcode> {
        lock(&self.0).take()
    }

    /// Login is over: a passcode typed now has nowhere to go.
    pub(crate) fn close(&self) {
        *lock(&self.0) = Slot::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_four_ascii_digits() {
        assert_eq!(Passcode::parse("0429").unwrap().bytes(), b"0429");
        for bad in ["", "123", "12345", "12a4", " 123", "１２３４", "12\n4", "-123"] {
            let e = Passcode::parse(bad).unwrap_err();
            assert_eq!(e.to_string(), "The passcode is 4 digits (0-9).", "{bad:?}");
        }
    }

    #[test]
    fn never_shows_the_digits() {
        let p = Passcode::parse("8642").unwrap();
        assert!(!format!("{p:?}").contains("8642"));
        let mut s = Slot::Wanted;
        s.submit("8642").unwrap();
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("8642") && !dbg.contains("56, 54"), "{dbg}");
    }

    #[test]
    fn submit_only_while_wanted() {
        let mut s = Slot::Idle;
        let e = s.submit("1234").unwrap_err();
        assert!(!e.to_string().contains("1234"));
        assert!(s.take().is_none());
        s = Slot::Wanted;
        assert!(s.submit("12x4").is_err());
        assert!(matches!(s, Slot::Wanted), "a refused passcode keeps waiting");
        s.submit("1234").unwrap();
        assert!(s.submit("5678").is_err(), "one passcode per request");
        assert_eq!(s.take().unwrap().bytes(), b"1234");
        assert!(matches!(s, Slot::Idle));
    }
}
