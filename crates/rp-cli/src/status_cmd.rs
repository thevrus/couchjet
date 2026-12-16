//! `rp discover` and `rp status`: what answers the discovery probe, as text or with `--json`.
//! The JSON is the console's own discovery reply and carries no key or PSN identifier.

use crate::args::{Fail, plain};
use rp_proto::discovery::{Host, HostState};
use rp_proto::target::Console;
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::Duration;

const NONE_FOUND: &str = "no consoles found (same subnet? Remote Play enabled?)";

pub fn host_json(h: &Host) -> Value {
    json!({
        "addr": h.addr.to_string(),
        "console": match h.console() { Console::Ps5 => "ps5", Console::Ps4 => "ps4" },
        "state": match h.state { HostState::Ready => "ready", HostState::Standby => "standby", HostState::Unknown => "unknown" },
        "host_name": h.host_name,
        "host_id": h.host_id,
        "system_version": h.system_version,
        "running_app_name": h.running_app_name,
        "running_app_titleid": h.running_app_titleid,
    })
}

fn print_host(h: &Host) {
    println!(
        "{:<15} {:?} {:?}  {}  id={}  fw={}  app={}",
        h.addr,
        h.console(),
        h.state,
        plain(h.host_name.as_deref().unwrap_or("?")),
        plain(h.host_id.as_deref().unwrap_or("?")),
        plain(h.system_version.as_deref().unwrap_or("?")),
        plain(h.running_app_name.as_deref().unwrap_or("-")),
    );
}

pub fn discover(target: Option<IpAddr>, json: bool) -> Result<(), Fail> {
    let hosts = rp_net::discovery::discover(target, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    if hosts.is_empty() {
        return Err(Fail::not_found(NONE_FOUND));
    }
    if json {
        println!("{}", Value::Array(hosts.iter().map(host_json).collect()));
    } else {
        hosts.iter().for_each(print_host);
    }
    Ok(())
}

/// One unicast probe. Sends nothing but the discovery request.
pub fn status(ip: IpAddr, json: bool) -> Result<(), Fail> {
    let host = rp_net::discovery::probe(ip, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    let Some(h) = host else { return Err(Fail::not_found(format!("no answer from {ip}: it is off, or not on this network"))) };
    if json {
        println!("{}", host_json(&h));
    } else {
        print_host(&h);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Host {
        Host {
            addr: "10.0.0.7".parse().unwrap(),
            state: HostState::Standby,
            host_name: Some("Den".into()),
            host_type: Some("PS5".into()),
            host_id: Some("A1B2C3D4E5F6".into()),
            host_request_port: Some(997),
            system_version: Some("09000000".into()),
            protocol_version: Some("00030010".into()),
            running_app_titleid: None,
            running_app_name: None,
        }
    }

    #[test]
    fn text_output_has_no_control_characters() {
        assert_eq!(plain("Den\x1b[31m\nred\r"), "Den[31mred");
        assert_eq!(plain("Plain name"), "Plain name");
    }

    #[test]
    fn discover_json_shape() {
        let v = host_json(&host());
        assert_eq!(
            v,
            json!({
                "addr": "10.0.0.7",
                "console": "ps5",
                "state": "standby",
                "host_name": "Den",
                "host_id": "A1B2C3D4E5F6",
                "system_version": "09000000",
                "running_app_name": null,
                "running_app_titleid": null,
            })
        );
    }

    #[test]
    fn running_app_and_ps4_show_up() {
        let h = Host {
            state: HostState::Ready,
            protocol_version: Some("00020020".into()),
            running_app_name: Some("Game".into()),
            running_app_titleid: Some("CUSA00001".into()),
            ..host()
        };
        let v = host_json(&h);
        assert_eq!((v["console"].as_str(), v["state"].as_str()), (Some("ps4"), Some("ready")));
        assert_eq!((v["running_app_name"].as_str(), v["running_app_titleid"].as_str()), (Some("Game"), Some("CUSA00001")));
    }
}
