//! LAN discovery for the native apps: `rp_proto::discovery` as is. Every call blocks for up
//! to its timeout; the app runs them off the main thread.

use rp_proto::discovery::{self, Host, HostState};
use rp_proto::target::Console;
use std::net::IpAddr;
use std::time::Duration;

/// A console's discovery reply. `standby`: it answered `620 Server Standby` (rest mode).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FoundConsole {
    pub address: String,
    pub standby: bool,
    pub name: Option<String>,
    pub host_id: Option<String>,
    pub is_ps5: bool,
    pub system_version: Option<String>,
    pub running_app: Option<String>,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum DiscoveryError {
    /// Nothing can answer at it, so the app treats it like silence.
    #[error("not an IP address: {address}")]
    NotAnAddress { address: String },
    #[error("{message}")]
    Network { message: String },
}

/// SRCH to every console on the LAN (broadcast), or to `target` only, collecting replies for
/// the whole `timeout_ms`. Each console appears once, with its latest reply.
#[uniffi::export]
pub fn discover_consoles(target: Option<String>, timeout_ms: u32) -> Result<Vec<FoundConsole>, DiscoveryError> {
    let target = target.map(|t| ip(&t)).transpose()?;
    let hosts = rp_net::discovery::discover(target, timeout(timeout_ms)).map_err(network)?;
    Ok(hosts.iter().map(found).collect())
}

/// The first reply from the console at `address`, as soon as it arrives; `None` when it
/// stays silent for `timeout_ms`. Callers time it to measure the round trip.
#[uniffi::export]
pub fn probe_console(address: String, timeout_ms: u32) -> Result<Option<FoundConsole>, DiscoveryError> {
    let host = rp_net::discovery::probe(ip(&address)?, timeout(timeout_ms)).map_err(network)?;
    Ok(host.as_ref().map(found))
}

/// SRCH to every host of each `subnets` entry (CIDR, `/22` to `/32`), one address at a time,
/// collecting replies for the whole `timeout_ms`. For where broadcast can't go: iOS sends no
/// broadcast without Apple's multicast entitlement, but unicast needs only Local Network access.
#[uniffi::export]
pub fn sweep_consoles(subnets: Vec<String>, timeout_ms: u32) -> Result<Vec<FoundConsole>, DiscoveryError> {
    let parsed = subnets
        .iter()
        .map(|s| discovery::Subnet::parse(s).ok_or_else(|| DiscoveryError::NotAnAddress { address: s.clone() }))
        .collect::<Result<Vec<_>, _>>()?;
    let hosts = rp_net::discovery::discover_sweep(&parsed, timeout(timeout_ms)).map_err(network)?;
    Ok(hosts.iter().map(found).collect())
}

fn ip(address: &str) -> Result<IpAddr, DiscoveryError> {
    address.parse().map_err(|_| DiscoveryError::NotAnAddress { address: address.to_owned() })
}

fn timeout(ms: u32) -> Duration {
    Duration::from_millis(ms.into())
}

fn network(e: std::io::Error) -> DiscoveryError {
    DiscoveryError::Network { message: format!("discovery: {e}") }
}

fn found(h: &Host) -> FoundConsole {
    FoundConsole {
        address: h.addr.to_string(),
        standby: h.state == HostState::Standby,
        name: h.host_name.clone(),
        host_id: h.host_id.clone(),
        is_ps5: h.console() == Console::Ps5,
        system_version: h.system_version.clone(),
        running_app: h.running_app_name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_fields_reach_the_app() {
        let raw = b"HTTP/1.1 620 Server Standby\nhost-id:AABBCCDDEEFF\nhost-name:Living Room\n\
                    device-discovery-protocol-version:00030010\nsystem-version:09050000\n\
                    running-app-name:Astro Bot\n\0";
        let h = discovery::parse_response("192.168.1.20".parse().unwrap(), raw).unwrap();
        assert_eq!(
            found(&h),
            FoundConsole {
                address: "192.168.1.20".into(),
                standby: true,
                name: Some("Living Room".into()),
                host_id: Some("AABBCCDDEEFF".into()),
                is_ps5: true,
                system_version: Some("09050000".into()),
                running_app: Some("Astro Bot".into()),
            }
        );
    }

    #[test]
    fn a_name_is_not_an_address() {
        assert!(matches!(probe_console("ps5.local".into(), 1), Err(DiscoveryError::NotAnAddress { .. })));
        assert!(matches!(discover_consoles(Some("".into()), 1), Err(DiscoveryError::NotAnAddress { .. })));
    }
}
