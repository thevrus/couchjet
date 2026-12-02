//! `rp psn ...`: PSN sign-in for pairing, and the kept sign-in for play away from home.
//! Nothing here prints a token; the account ID is printed only by `rp psn`, whose job it is.

use rp_psn::Account;
use std::io::{self, BufRead, IsTerminal, Write};

/// Sign in once, print the account ID that `rp regist` needs. Saves nothing.
pub fn account_id() -> Result<(), String> {
    let id = rp_psn::fetch_account_id(&prompt_code()?).map_err(code_hint)?;
    println!("\nPSN account ID (base64): {id}");
    Ok(())
}

/// Sign in and keep the sign-in in the Keychain.
pub fn login() -> Result<(), String> {
    Account::keychain().sign_in(&prompt_code()?).map_err(code_hint)?;
    println!("\nSigned in. The sign-in is saved in your Keychain; `rp psn logout` removes it.");
    Ok(())
}

/// `--json` prints only each console's name and whether Remote Play is on, never its PSN id.
pub fn consoles(json: bool) -> Result<(), String> {
    let list = Account::keychain().consoles().map_err(|e| match e {
        rp_psn::Error::NotSignedIn | rp_psn::Error::SignInExpired => format!("{e}\nRun `rp psn login`."),
        e => e.to_string(),
    })?;
    if json {
        let items: Vec<_> = list.iter().map(|c| serde_json::json!({ "name": c.name, "remote_play": c.remote_play })).collect();
        println!("{}", serde_json::Value::Array(items));
        return Ok(());
    }
    if list.is_empty() {
        println!("No PS5 is linked to this account.");
    }
    for c in list {
        println!("{:<32} Remote Play {}", c.name, if c.remote_play { "on" } else { "off (turn it on in the PS5's settings)" });
    }
    Ok(())
}

pub fn logout() -> Result<(), String> {
    Account::keychain().sign_out().map_err(|e| e.to_string())?;
    println!("Signed out.");
    Ok(())
}

fn code_hint(e: rp_psn::Error) -> String {
    format!("{e}\nThe code is single-use and expires fast; run again and paste right away.")
}

/// Opens the PSN sign-in page and reads the redirect URL the person pastes back.
fn prompt_code() -> Result<String, String> {
    let url = rp_psn::login_url();
    let opener = if cfg!(target_os = "macos") { "open" } else if cfg!(windows) { "explorer" } else { "xdg-open" };
    // Only pop the browser for an interactive run; piped input already has the URL.
    if io::stdin().is_terminal() && !std::process::Command::new(opener).arg(&url).status().is_ok_and(|s| s.success()) {
        println!("Open this URL in a browser:\n\n{url}\n");
    }
    println!("1. Sign in to PSN in the browser.");
    println!("2. You'll land on {} (blank or error page is fine).", rp_psn::REDIRECT_URL);
    println!("3. Copy the full address bar URL and paste it here.\n");
    print!("Redirect URL: ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
    rp_psn::extract_code(&line).map_err(code_hint)
}
