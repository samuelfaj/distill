// Modified for Distill by Samuel Fajreldines, 2026.
//! Screenshots and page checks across viewports over the DevTools protocol (upstream `lib/matrix.mjs`, `100x shots`).

use crate::{CmdResult, Ctx, args};

pub mod browser;
pub mod cdp;

pub use browser::find_browser;
pub use cdp::{Browser, LaunchOptions, Page, PageProblem};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("shots")
}

pub const BROWSERS_USAGE: &str = "
100x browsers [--check]

Prints the browser `100x shots` will use and its version. Distill never installs a browser: it looks for
X100_BROWSER, then Google Chrome, Google Chrome Canary, Chromium, Microsoft Edge or Brave Browser where
this system installs them, and exits 0 when one is found. With none it prints \"not available\" and exits 1,
with or without --check.
";

const BROWSER_CHOICES: &str = "Looked for Google Chrome, Google Chrome Canary, Chromium, Microsoft Edge and Brave Browser in /Applications and ~/Applications, google-chrome, google-chrome-stable, chromium, chromium-browser, microsoft-edge and brave-browser on PATH, and the usual Chrome, Edge and Brave install paths on Windows. Set X100_BROWSER to a browser path.";

pub fn run_browsers(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    args::parse(argv, &[("check", false)], false)?;
    let Some(path) = find_browser() else {
        ctx.say("not available");
        ctx.say(BROWSER_CHOICES);
        return Ok(1);
    };
    let mut browser = Browser::launch(&path, &LaunchOptions { sound: true })?;
    let version = browser.call("Browser.getVersion", serde_json::Value::Null, None)?;
    let product = version
        .get("product")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown browser");
    ctx.say(format!("{product} at {}", path.display()));
    Ok(0)
}
