//! Couchjet's library window.
//!
//! `couchjet` opens the first-launch page, and Search asks this network for a PlayStation.
//! `couchjet --preview` shows the console page with no console behind it, to look at the
//! layout. Play is not wired to the engine yet.

use std::time::Duration;

use rp_proto::discovery;
use rp_windows::{Screen, Shell};

slint::include_modules!();

/// How long a search listens for answers, as `rp discover` does.
const LISTEN: Duration = Duration::from_secs(2);

fn main() {
    let mut shell = Shell::new();
    if std::env::args().any(|arg| arg == "--preview") {
        shell.preview();
    }
    let ui = Library::new().expect("the library window");
    show(&ui, &shell);

    let weak = ui.as_weak();
    ui.on_search(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_searching() {
            return;
        }
        ui.set_searching(true);
        let mut shell = read(&ui);
        let weak = weak.clone();
        std::thread::spawn(move || {
            // Discovery only broadcasts a search. It does not connect, so it takes no session.
            let hosts = discovery::discover(None, LISTEN).unwrap_or_default();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                shell.smoother = ui.get_smoother();
                shell.searched(&hosts);
                show(&ui, &shell);
                ui.set_searching(false);
            });
        });
    });
    let weak = ui.as_weak();
    ui.on_toggle_smoother(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_smoother(!ui.get_smoother());
    });

    ui.run().expect("the library window closed");
}

fn read(ui: &Library) -> Shell {
    let mut shell = Shell::new();
    shell.screen = match ui.get_screen().as_str() {
        "missing" => Screen::Missing,
        "console" => Screen::Console,
        _ => Screen::Welcome,
    };
    shell.smoother = ui.get_smoother();
    shell.console = ui.get_console().to_string();
    shell.status = ui.get_status().to_string();
    shell
}

fn show(ui: &Library, shell: &Shell) {
    ui.set_screen(
        match shell.screen {
            Screen::Welcome => "welcome",
            Screen::Missing => "missing",
            Screen::Console => "console",
        }
        .into(),
    );
    ui.set_smoother(shell.smoother);
    ui.set_console(shell.console.as_str().into());
    ui.set_status(shell.status.as_str().into());
}
