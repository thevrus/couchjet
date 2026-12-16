//! Console/firmware target.
//!
//! The numeric order matters: protocol code branches on `target < Ps4_10` ("pre10")
//! and on `is_ps5()` (`>= Ps5Unknown`).

#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u32)]
pub enum Target {
    Ps4Unknown = 0,
    Ps4_8 = 800,
    Ps4_9 = 900,
    Ps4_10 = 1000,
    Ps5Unknown = 1_000_000,
    Ps5_1 = 1_000_100,
}

impl Target {
    pub fn is_ps5(self) -> bool {
        self >= Target::Ps5Unknown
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

    /// Map a discovery `system-version` to a target.
    /// `system_version` is parsed like C `atoi`.
    pub fn from_system_version(system_version: &str, is_ps5: bool) -> Target {
        let version = crate::http::c_atoi(system_version);
        if version >= 8_050_001 && is_ps5 {
            Target::Ps5_1
        } else if version >= 8_050_000 && is_ps5 {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_match_protocol() {
        assert_eq!(Target::Ps4Unknown as u32, 0);
        assert_eq!(Target::Ps4_8 as u32, 800);
        assert_eq!(Target::Ps4_9 as u32, 900);
        assert_eq!(Target::Ps4_10 as u32, 1000);
        assert_eq!(Target::Ps5Unknown as u32, 1_000_000);
        assert_eq!(Target::Ps5_1 as u32, 1_000_100);
        assert!(Target::Ps5Unknown.is_ps5() && !Target::Ps4_10.is_ps5());
    }

    #[test]
    fn system_version_mapping() {
        assert_eq!(Target::from_system_version("09050000", true), Target::Ps5_1);
        assert_eq!(
            Target::from_system_version("08050000", true),
            Target::Ps5Unknown
        );
        assert_eq!(
            Target::from_system_version("08050000", false),
            Target::Ps4_10
        );
        assert_eq!(
            Target::from_system_version("11020001", false),
            Target::Ps4_10
        );
        assert_eq!(
            Target::from_system_version("07020001", false),
            Target::Ps4_9
        );
        assert_eq!(
            Target::from_system_version("06720001", false),
            Target::Ps4_8
        );
        assert_eq!(Target::from_system_version("", false), Target::Ps4Unknown);
        assert_eq!(
            Target::from_system_version("garbage", true),
            Target::Ps4Unknown
        );
    }
}
