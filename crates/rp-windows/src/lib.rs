//! The library window's screens, before a console is found and after one is.
//!
//! SwiftUI stays the Apple shell. This is the Windows library: the same words as the Mac
//! finding screen and the console page. The game is not drawn here, and Play is not wired to
//! the engine yet, so the window says so instead of pretending.

use rp_proto::discovery::{Host, HostState};

/// Which page the library window is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// First launch: what the console needs, then a search.
    Welcome,
    /// A search that found no console.
    Missing,
    /// A console the search found.
    Console,
}

/// What the library window is showing, and the one setting that changes the picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub screen: Screen,
    /// Smoother motion: 30 fps games shown at 60. On, as on the Mac when the display can take it.
    pub smoother: bool,
    /// The console's name. Empty until one is found.
    pub console: String,
    /// What the console answered: awake, or asleep in rest mode.
    pub status: String,
}

impl Shell {
    pub fn new() -> Self {
        Self {
            screen: Screen::Welcome,
            smoother: true,
            console: String::new(),
            status: String::new(),
        }
    }

    /// What a search on this network answered. The first console found gets the page.
    pub fn searched(&mut self, hosts: &[Host]) {
        let Some(host) = hosts.first() else {
            self.console.clear();
            self.status.clear();
            self.screen = Screen::Missing;
            return;
        };
        self.console = host.host_name.clone().unwrap_or_else(|| "PlayStation".to_string());
        self.status = match host.state {
            HostState::Ready => "Ready",
            HostState::Standby => "Asleep in rest mode",
            HostState::Unknown => "Found on this network",
        }
        .to_string();
        self.screen = Screen::Console;
    }

    /// The console page with no console behind it, to look at the layout.
    pub fn preview(&mut self) {
        self.console = "PS5".to_string();
        self.status = "Preview, not a console on this network".to_string();
        self.screen = Screen::Console;
    }
}

impl Default for Shell {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{Screen, Shell};
    use rp_proto::discovery::{Host, HostState};

    fn host(name: Option<&str>, state: HostState) -> Host {
        Host {
            addr: [10, 0, 0, 7].into(),
            state,
            host_name: name.map(str::to_string),
            host_type: None,
            host_id: None,
            host_request_port: None,
            system_version: None,
            protocol_version: None,
            running_app_titleid: None,
            running_app_name: None,
        }
    }

    #[test]
    fn a_search_that_finds_nothing_says_so() {
        let mut shell = Shell::new();
        assert_eq!(shell.screen, Screen::Welcome);
        shell.searched(&[]);
        assert_eq!(shell.screen, Screen::Missing);
        assert!(shell.console.is_empty() && shell.status.is_empty());
    }

    #[test]
    fn a_found_console_gets_its_own_name_and_state() {
        let mut shell = Shell::new();
        shell.searched(&[host(Some("Den"), HostState::Standby)]);
        assert_eq!(shell.screen, Screen::Console);
        assert_eq!((shell.console.as_str(), shell.status.as_str()), ("Den", "Asleep in rest mode"));
        shell.searched(&[host(None, HostState::Ready)]);
        assert_eq!((shell.console.as_str(), shell.status.as_str()), ("PlayStation", "Ready"));
        shell.searched(&[]);
        assert_eq!(shell.screen, Screen::Missing, "a later search that finds nothing");
    }
}
