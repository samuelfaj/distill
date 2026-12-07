// Modified for Distill by Samuel Fajreldines, 2026.
//! Finds an installed Chrome-family browser. Distill never installs one.

use std::path::PathBuf;

/// The browser an explicit `X100_BROWSER` or an installed Chrome family browser.
///
/// The search order is `X100_BROWSER`, the macOS application bundles, the
/// Linux program names on `PATH`, then the Windows install folders.
pub fn find_browser() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("X100_BROWSER").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path));
    }
    if let Some(path) = macos_browser() {
        return Some(path);
    }
    if let Some(path) = path_browser() {
        return Some(path);
    }
    windows_browser()
}

const MACOS_APPS: &[(&str, &str)] = &[
    ("Google Chrome", "Google Chrome"),
    ("Google Chrome Canary", "Google Chrome Canary"),
    ("Chromium", "Chromium"),
    ("Microsoft Edge", "Microsoft Edge"),
    ("Brave Browser", "Brave Browser"),
];

fn macos_browser() -> Option<PathBuf> {
    let mut bases = vec![PathBuf::from("/Applications")];
    if let Some(home) = distill_dirs::home_dir() {
        bases.push(home.join("Applications"));
    }
    for (app, executable) in MACOS_APPS {
        for base in &bases {
            let path = base
                .join(format!("{app}.app"))
                .join("Contents")
                .join("MacOS")
                .join(executable);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

const PATH_NAMES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "microsoft-edge",
    "brave-browser",
];

fn path_browser() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        for name in PATH_NAMES {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

const WINDOWS_PATHS: &[(&str, &[&str])] = &[
    (
        "PROGRAMFILES",
        &[
            "Google/Chrome/Application/chrome.exe",
            "Microsoft/Edge/Application/msedge.exe",
            "BraveSoftware/Brave-Browser/Application/brave.exe",
        ],
    ),
    (
        "PROGRAMFILES(X86)",
        &[
            "Google/Chrome/Application/chrome.exe",
            "Microsoft/Edge/Application/msedge.exe",
            "BraveSoftware/Brave-Browser/Application/brave.exe",
        ],
    ),
    (
        "LOCALAPPDATA",
        &[
            "Google/Chrome/Application/chrome.exe",
            "BraveSoftware/Brave-Browser/Application/brave.exe",
        ],
    ),
];

fn windows_browser() -> Option<PathBuf> {
    for (variable, relatives) in WINDOWS_PATHS {
        let Some(base) = std::env::var_os(variable) else {
            continue;
        };
        let base = PathBuf::from(base);
        for relative in *relatives {
            let path = relative
                .split('/')
                .fold(base.clone(), |path, part| path.join(part));
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}
