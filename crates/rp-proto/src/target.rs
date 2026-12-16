//! The console: its model ([`Console`]) and, once known, its firmware generation ([`Target`]).
//! Every PS4/PS5 wire choice is a method here, so callers never branch on the model themselves.

use crate::av::AvVersion;
use crate::controller::StateVersion;

/// The console model, as discovery tells it apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Console {
    Ps4,
    Ps5,
}

impl Console {
    /// Discovery (SRCH and WAKEUP) UDP port.
    pub const fn discovery_port(self) -> u16 {
        match self {
            Console::Ps4 => 987,
            Console::Ps5 => 9302,
        }
    }

    /// `device-discovery-protocol-version` value.
    pub fn discovery_proto(self) -> &'static str {
        match self {
            Console::Ps4 => "00020020",
            Console::Ps5 => "00030010",
        }
    }

    /// The far corner of the touchpad grid touch positions are scaled to: DualShock 4 on a PS4,
    /// DualSense on a PS5.
    pub fn touchpad_max(self) -> (u16, u16) {
        match self {
            Console::Ps4 => (1920, 942),
            Console::Ps5 => (1919, 1079),
        }
    }

    /// The target a session init starts from: the newest generation of the model. A console on
    /// other firmware answers with its own `RP-Version`, and the request is sent again.
    pub fn newest_target(self) -> Target {
        match self {
            Console::Ps4 => Target::Ps4_10,
            Console::Ps5 => Target::Ps5_1,
        }
    }
}

/// The ctrl and registration HTTP requests, whose paths depend on the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    SessionInit,
    Ctrl,
    Regist,
}

/// Console model and firmware generation.
#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Ps4Unknown,
    Ps4_8,
    Ps4_9,
    Ps4_10,
    Ps5Unknown,
    Ps5_1,
}

impl Target {
    pub fn console(self) -> Console {
        match self {
            Target::Ps4Unknown | Target::Ps4_8 | Target::Ps4_9 | Target::Ps4_10 => Console::Ps4,
            Target::Ps5Unknown | Target::Ps5_1 => Console::Ps5,
        }
    }

    pub fn is_ps5(self) -> bool {
        self.console() == Console::Ps5
    }

    /// PS4 before firmware 10 (or of unknown firmware): the older registration scheme, its own
    /// keys, and no `RP-StartBitrate`.
    pub fn is_ps4_pre10(self) -> bool {
        matches!(self, Target::Ps4Unknown | Target::Ps4_8 | Target::Ps4_9)
    }

    /// `RP-Version` header value.
    pub fn rp_version(self) -> Option<&'static str> {
        match self {
            Target::Ps4_8 => Some("8.0"),
            Target::Ps4_9 => Some("9.0"),
            Target::Ps4_10 => Some("10.0"),
            Target::Ps5_1 => Some("1.0"),
            Target::Ps4Unknown | Target::Ps5Unknown => None,
        }
    }

    /// The target a console of model `console` names with this `RP-Version` value.
    pub fn from_rp_version(rp_version: &str, console: Console) -> Option<Target> {
        match (console, rp_version) {
            (Console::Ps5, "1.0") => Some(Target::Ps5_1),
            (Console::Ps4, "8.0") => Some(Target::Ps4_8),
            (Console::Ps4, "9.0") => Some(Target::Ps4_9),
            (Console::Ps4, "10.0") => Some(Target::Ps4_10),
            _ => None,
        }
    }

    /// Map a discovery `system-version` to a target.
    /// `system_version` is parsed like C `atoi`.
    pub fn from_system_version(system_version: &str, console: Console) -> Target {
        let version = crate::http::c_atoi(system_version);
        let ps5 = console == Console::Ps5;
        if version >= 8_050_001 && ps5 {
            Target::Ps5_1
        } else if version >= 8_050_000 && ps5 {
            Target::Ps5Unknown
        } else if version >= 8_000_000 {
            Target::Ps4_10
        } else if version >= 7_000_000 {
            Target::Ps4_9
        } else if version > 0 {
            Target::Ps4_8
        } else {
            Target::Ps4Unknown
        }
    }

    pub fn request_path(self, endpoint: Endpoint) -> &'static str {
        let old = matches!(self, Target::Ps4_8 | Target::Ps4_9);
        match (endpoint, old, self.console()) {
            (Endpoint::SessionInit, true, _) => "/sce/rp/session",
            (Endpoint::SessionInit, false, Console::Ps5) => "/sie/ps5/rp/sess/init",
            (Endpoint::SessionInit, false, Console::Ps4) => "/sie/ps4/rp/sess/init",
            (Endpoint::Ctrl, true, _) => "/sce/rp/session/ctrl",
            (Endpoint::Ctrl, false, Console::Ps5) => "/sie/ps5/rp/sess/ctrl",
            (Endpoint::Ctrl, false, Console::Ps4) => "/sie/ps4/rp/sess/ctrl",
            (Endpoint::Regist, true, _) => "/sce/rp/regist",
            (Endpoint::Regist, false, Console::Ps5) => "/sie/ps5/rp/sess/rgst",
            (Endpoint::Regist, false, Console::Ps4) => "/sie/ps4/rp/sess/rgst",
        }
    }

    /// Takion protocol version, also the BIG `client_version`.
    pub fn takion_version(self) -> u32 {
        match self.av_version() {
            AvVersion::V7 => 7,
            AvVersion::V9 => 9,
            AvVersion::V12 => 12,
        }
    }

    /// AV header layout of the stream.
    pub fn av_version(self) -> AvVersion {
        match self.console() {
            Console::Ps4 => AvVersion::V9,
            Console::Ps5 => AvVersion::V12,
        }
    }

    /// Controller state layout of the stream.
    pub fn input_version(self) -> StateVersion {
        match self.av_version() {
            AvVersion::V12 => StateVersion::V12,
            AvVersion::V7 | AvVersion::V9 => StateVersion::V9,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_version_mapping() {
        use Console::{Ps4, Ps5};
        assert_eq!(Target::from_system_version("09050000", Ps5), Target::Ps5_1);
        assert_eq!(Target::from_system_version("08050000", Ps5), Target::Ps5Unknown);
        assert_eq!(Target::from_system_version("08050000", Ps4), Target::Ps4_10);
        assert_eq!(Target::from_system_version("11020001", Ps4), Target::Ps4_10);
        assert_eq!(Target::from_system_version("07020001", Ps4), Target::Ps4_9);
        assert_eq!(Target::from_system_version("06720001", Ps4), Target::Ps4_8);
        assert_eq!(Target::from_system_version("", Ps4), Target::Ps4Unknown);
        assert_eq!(Target::from_system_version("garbage", Ps5), Target::Ps4Unknown);
    }

    #[test]
    fn rp_version_round_trips() {
        for t in [Target::Ps4_8, Target::Ps4_9, Target::Ps4_10, Target::Ps5_1] {
            assert_eq!(Target::from_rp_version(t.rp_version().unwrap(), t.console()), Some(t));
        }
        assert_eq!(Target::from_rp_version("1.0", Console::Ps4), None);
    }

    #[test]
    fn paths() {
        assert_eq!(Target::Ps4_9.request_path(Endpoint::SessionInit), "/sce/rp/session");
        assert_eq!(Target::Ps4_10.request_path(Endpoint::SessionInit), "/sie/ps4/rp/sess/init");
        assert_eq!(Target::Ps5Unknown.request_path(Endpoint::Regist), "/sie/ps5/rp/sess/rgst");
        assert_eq!(Target::Ps4Unknown.request_path(Endpoint::Ctrl), "/sie/ps4/rp/sess/ctrl");
    }
}
