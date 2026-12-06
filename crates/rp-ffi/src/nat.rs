//! The network check before internet play: `rp_psn::nat_check_default` for the native apps.
//! Blocks for up to a few seconds (longer when no STUN server answers); the app runs it off the
//! main thread. The public address stays out of the result, so it can't reach logs or analytics.

use rp_psn::NatMapping;

/// How this network maps UDP to the internet (RFC 5780 section 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapping {
    /// This device has a public address of its own.
    NoNat,
    /// The same public port for every destination: hole punching should work.
    EndpointIndependent,
    /// A different public port per destination: internet play may fail.
    EndpointDependent,
    /// Only one STUN server answered, so the check could not compare.
    Unknown,
    /// No STUN server answered: UDP is blocked, or there is no internet.
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NetworkCheck {
    pub mapping: NetworkMapping,
    /// Behind carrier-grade NAT as well (100.64.0.0/10), as on most mobile data.
    pub carrier_nat: bool,
}

/// Asks two STUN servers from one socket how this network maps it. Never touches PSN or a console.
#[uniffi::export]
pub fn check_network() -> NetworkCheck {
    let Ok(check) = rp_psn::nat_check_default() else {
        return NetworkCheck { mapping: NetworkMapping::Blocked, carrier_nat: false };
    };
    let mapping = match check.mapping {
        NatMapping::NoNat => NetworkMapping::NoNat,
        NatMapping::EndpointIndependent => NetworkMapping::EndpointIndependent,
        NatMapping::EndpointDependent => NetworkMapping::EndpointDependent,
        NatMapping::OneServer => NetworkMapping::Unknown,
        NatMapping::NoAnswer => NetworkMapping::Blocked,
    };
    NetworkCheck { mapping, carrier_nat: check.carrier_nat }
}
