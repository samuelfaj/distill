// Modified for Distill by Samuel Fajreldines, 2026.
//! Screenshots and page checks across viewports over the DevTools protocol (upstream `lib/matrix.mjs`, `100x shots`).

use crate::{CmdResult, Ctx, args};

pub mod browser;
pub mod cdp;
pub mod checks;
pub mod image;
pub mod matrix;
pub mod recipe;
pub mod sheet;

pub use browser::find_browser;
pub use cdp::{Browser, LaunchOptions, Page, PageProblem, cleanup_orphan_browsers};
pub use image::{BLANK_SHARE, MIN_SIDE, inspect_image};

pub const USAGE: &str = "
100x shots <url|file|folder> [options]

Opens the target in headless Chromium at many viewports and device pixel ratios, takes a screenshot per state,
and runs mechanical checks. Broken means a real defect (overflow, cut-off text, stretched or blurry canvas,
broken image, console error, failed step, blank page). Weak means a guideline miss (tap target under 44px,
text under 12px on phones, overlapping controls, no viewport meta). Info is context.
It also saves every string the page showed, once each and one per line, in texts.txt next to the screenshots.
Those are the words a person reads, including text a script put there, so `100x text lint <texts.txt> --profile ui` checks the real copy.

Options
  --label <name>        Folder under .100x/shots. Default \"run\". Use core, build, pass-1, pass-2, pass-3, must-not-break, final.
  --out <dir>           Exact output folder. Overrides --label.
  --matrix <name>       standard, phone, tablet, desktop, all, all-rotate. Default standard. all-rotate adds a rotate test.
  --viewports <list>    WIDTHxHEIGHT[@DPR] comma list, for example 390x844@3,844x390@3. Overrides --matrix.
  --steps <file|json>   States to reach. [{\"click\":\"text=Start\"},{\"wait\":500},{\"shot\":\"playing\"}]
                        Actions. goto click tap dblclick hover fill press type wait waitFor scroll eval viewport shot.
  --init-script <file>  JavaScript run before the page loads. Seed localStorage to test late game numbers.
  --wait <ms|selector>  Extra wait after load.
  --resize-test         After the states, rotate the viewport without reloading and check again.
  --full-page           Full page screenshots instead of the viewport.
  --no-checks           Screenshots only.
  --sound               Leave audio on. Default is muted.
  --fail-on-broken      Exit code 1 when anything is broken.
  --json                Print the whole result as JSON.
";

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    matrix::run_command(ctx, argv)
}

pub const BROWSERS_USAGE: &str = "
100x browsers [--check]

Prints the browser `100x shots` will use and its version. Distill never installs a browser: it looks for
X100_BROWSER, then Google Chrome, Google Chrome Canary, Chromium, Microsoft Edge or Brave Browser where
this system installs them, and exits 0 when one is found. With none it prints \"not available\" and exits 1,
with or without --check.
";

pub(crate) const BROWSER_CHOICES: &str = "Looked for Google Chrome, Google Chrome Canary, Chromium, Microsoft Edge and Brave Browser in /Applications and ~/Applications, google-chrome, google-chrome-stable, chromium, chromium-browser, microsoft-edge and brave-browser on PATH, and the usual Chrome, Edge and Brave install paths on Windows. Set X100_BROWSER to a browser path.";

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
