// Modified for Distill by Samuel Fajreldines, 2026.
//! One picture per real pair, with the arms named, made after the scoring
//! (upstream `lib/eval/pictures.mjs`).

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::Fail;
use crate::gallery::page::file_url;

use super::blind::{ORDERS, load_config, paths, read_json};
use super::tally::{ScoreOptions, bakeoff_report, score_bakeoff};
use super::words::{are, plural};

pub const MAX_PICTURE: usize = 300 * 1024;
const QUALITIES: [u8; 4] = [80, 65, 50, 35];
const WIDTH: u32 = 1420;

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn montage(title: &str, arms: &[(String, bool, String, String)]) -> String {
    let mut rows = String::new();
    for (name, blank, phone, desktop) in arms {
        rows.push_str(&format!(
            "<div class=\"arm\"><h3>{}{}</h3><div class=\"shots\"><figure><img class=\"phone\" src=\"{phone}\"><figcaption>{} · phone</figcaption></figure><figure><img class=\"desktop\" src=\"{desktop}\"><figcaption>{} · desktop</figcaption></figure></div></div>",
            escape(name),
            if *blank { " (left no page)" } else { "" },
            escape(name),
            escape(name)
        ));
    }
    format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{}</title>\n<style>\nbody{{margin:0;background:#efece6;color:#1b1b1b;font:15px/1.35 ui-sans-serif,system-ui,sans-serif}}\n.row{{display:flex;gap:36px;padding:18px 22px 20px;width:{WIDTH}px;box-sizing:border-box}}\n.arm{{flex:1}}\nh3{{margin:0 0 10px;font-size:18px}}\n.shots{{display:flex;gap:14px;align-items:flex-start}}\nfigure{{margin:0}}\nfigcaption{{margin-top:6px;font-size:13px;color:#555}}\nimg{{display:block;border:1px solid #cfc9bd;background:#fff}}\n.phone{{width:200px}}\n.desktop{{width:460px}}\n</style>\n<div class=\"row\">{rows}</div>",
        escape(title)
    )
}

fn array(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn string(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_owned()
}

fn jpeg(png: &[u8], quality: u8) -> Result<Vec<u8>, Fail> {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|error| Fail::new(format!("Could not read a screenshot: {error}")))?;
    let mut out = Cursor::new(Vec::new());
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .encode_image(&image)
        .map_err(|error| Fail::new(format!("Could not write a picture: {error}")))?;
    Ok(out.into_inner())
}

pub struct Pictures {
    pub result: Value,
    pub pictures: Vec<Value>,
    pub screens: usize,
    pub report: PathBuf,
}

fn screen_of(dir: &Path, item: &Value, label: &str, name: &str) -> Option<PathBuf> {
    let id = string(item.get("id"));
    let side = if string(item.get("first")) == label {
        "A"
    } else {
        "B"
    };
    let file = paths(dir)
        .judge
        .join(format!("{}-{}", id, ORDERS[0]))
        .join(side)
        .join("screens")
        .join(name);
    file.exists().then_some(file)
}

fn outcome(pair: Option<&Value>) -> String {
    let Some(pair) = pair else {
        return "not judged".to_owned();
    };
    match string(pair.get("outcome")).as_str() {
        "win" => format!("{} won in both orders", string(pair.get("winner"))),
        "flip" => {
            "a flip: each order picked the page in its own A place, counted as a tie".to_owned()
        }
        _ => "a tie".to_owned(),
    }
}

fn fresh_work_dir() -> Result<PathBuf, Fail> {
    let base = std::env::temp_dir();
    for _ in 0..100 {
        let path = base.join(format!(
            "bakeoff-pictures-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(Fail::new("could not make a temporary pictures folder"))
}

/// Removes the work folder however `build_pictures` returns.
struct WorkDir(PathBuf);

impl WorkDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_screen(source: &Path, target: &Path) -> Result<(), Fail> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, target)?;
    Ok(())
}

fn unfinished(missing_count: usize, voided_count: usize) -> String {
    let missing = if missing_count > 0 {
        format!(
            "{} {} missing",
            plural(missing_count, "verdict"),
            are(missing_count)
        )
    } else {
        String::new()
    };
    let voided = if voided_count > 0 {
        format!("{voided_count} {} void", are(voided_count))
    } else {
        String::new()
    };
    let and = if missing_count > 0 && voided_count > 0 {
        " and "
    } else {
        ""
    };
    format!(
        "Judging is not finished: {missing}{and}{voided}. The gallery names the arms, so it would unblind the judges. Finish judging, run score, then run the gallery."
    )
}

pub fn build_pictures(
    dir: &Path,
    global: &Path,
    out: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<Pictures, Fail> {
    let where_ = paths(dir);
    let config = load_config(dir)?;
    let result = score_bakeoff(
        dir,
        global,
        ScoreOptions {
            min_decisive: super::tally::MIN_DECISIVE,
        },
    )?;
    let missing_count = array(result.get("missing")).len();
    let voided_count = array(result.get("voided")).len();
    if missing_count > 0 || voided_count > 0 {
        return Err(Fail::new(unfinished(missing_count, voided_count)));
    }
    let key = read_json(&where_.key, "the key")?;
    let real: Vec<Value> = array(key.get("items"))
        .iter()
        .filter(|item| string(item.get("kind")) == "real")
        .cloned()
        .collect();
    let arms: Vec<String> = array(key.get("arms"))
        .iter()
        .map(|arm| string(Some(arm)))
        .collect();
    let mut missing: Vec<String> = Vec::new();
    for item in &real {
        for arm in &arms {
            for name in ["phone.png", "desktop.png"] {
                if screen_of(dir, item, arm, name).is_none() {
                    missing.push(format!("{} {arm} {name}", string(item.get("id"))));
                }
            }
        }
    }
    if !missing.is_empty() {
        let shown = missing
            .iter()
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let more = if missing.len() > 2 { ", ..." } else { "" };
        return Err(Fail::new(format!(
            "The pairs were built without screenshots ({shown}{more}), so there is nothing to put in a picture. Build them without --no-capture."
        )));
    }
    let Some(browser_path) = crate::shots::find_browser() else {
        return Err(Fail::new(format!(
            "Pictures need a browser. {}",
            crate::shots::BROWSER_CHOICES
        )));
    };

    fs::create_dir_all(out)?;
    let work = WorkDir(fresh_work_dir()?);
    let mut written: Vec<(String, String, usize)> = Vec::new();
    progress(&format!(
        "Making {}. The browser starts first, which takes a few seconds.",
        plural(real.len(), "picture")
    ));
    let mut browser = crate::shots::Browser::launch(
        &browser_path,
        &crate::shots::LaunchOptions { sound: false },
    )?;
    {
        let mut page = browser.new_page()?;
        page.set_viewport(WIDTH, 560, 1.0, false, false)?;
        for item in &real {
            let brief_id = string(item.get("brief"));
            let brief = array(config.get("briefs"))
                .iter()
                .find(|brief| string(brief.get("id")) == brief_id)
                .cloned()
                .unwrap_or_else(|| serde_json::json!({ "title": "" }));
            let file = work.path().join(format!("{brief_id}.html"));
            let sides: Vec<(String, bool, String, String)> = arms
                .iter()
                .map(|arm| {
                    let blank = array(key.get("blank")).iter().any(|run| {
                        string(run.get("brief")) == brief_id && string(run.get("arm")) == *arm
                    });
                    (
                        arm.clone(),
                        blank,
                        file_url(&screen_of(dir, item, arm, "phone.png").unwrap_or_default()),
                        file_url(&screen_of(dir, item, arm, "desktop.png").unwrap_or_default()),
                    )
                })
                .collect();
            fs::write(&file, montage(&string(brief.get("title")), &sides))?;
            page.goto(&file_url(&file), 30_000)?;
            let png = page.screenshot(true)?;
            let mut chosen = Vec::new();
            for quality in QUALITIES {
                chosen = jpeg(&png, quality)?;
                if chosen.len() <= MAX_PICTURE {
                    break;
                }
            }
            if chosen.len() > MAX_PICTURE {
                return Err(Fail::new(format!(
                    "The picture for {brief_id} is {} KB at the lowest quality, over the {} KB limit.",
                    (chosen.len() as f64 / 1024.0).round() as i64,
                    MAX_PICTURE / 1024
                )));
            }
            fs::write(out.join(format!("{brief_id}.jpg")), &chosen)?;
            written.push((brief_id.clone(), format!("{brief_id}.jpg"), chosen.len()));
            progress(&format!(
                "  picture {} of {}: {}, {} KB",
                written.len(),
                real.len(),
                written
                    .last()
                    .map(|entry| entry.0.clone())
                    .unwrap_or_default(),
                (chosen.len() as f64 / 1024.0).round() as i64
            ));
        }
    }

    let mut lines: Vec<String> = vec![bakeoff_report(&result, &config).trim_end().to_owned()];
    lines.push(String::new());
    lines.push("## Pictures".to_owned());
    lines.push(String::new());
    lines.push(format!(
        "Each picture holds the opening screen on a phone and on a wide screen, the same screenshots the judge saw, each labelled with its arm and size. {} is on the left and {} on the right. The arms are named here because the judging is over. A picture is an overview, shrunk to stay under {} KB. The full-size screenshots are in the screens folder beside this report, and each line below links them.",
        arms[0],
        arms[1],
        MAX_PICTURE / 1024
    ));
    lines.push(String::new());
    for (brief_id, file, _) in &written {
        let title = array(config.get("briefs"))
            .iter()
            .find(|brief| string(brief.get("id")) == *brief_id)
            .map(|brief| string(brief.get("title")))
            .unwrap_or_else(|| brief_id.clone());
        let item = real
            .iter()
            .find(|item| string(item.get("brief")) == *brief_id)
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let pair = array(result.get("pairs"))
            .iter()
            .find(|pair| string(pair.get("brief")) == *brief_id);
        let mut originals = Vec::new();
        for arm in &arms {
            for size in ["phone", "desktop"] {
                let copy = Path::new("screens")
                    .join(brief_id)
                    .join(format!("{arm}-{size}.png"));
                let target = out.join(&copy);
                if let Some(source) = screen_of(dir, &item, arm, &format!("{size}.png")) {
                    copy_screen(&source, &target)?;
                }
                originals.push(format!(
                    "[{arm} {size}]({})",
                    copy.to_string_lossy().replace('\\', "/")
                ));
            }
        }
        lines.push(format!("### {title}"));
        lines.push(String::new());
        lines.push(format!("![{title}: {}]({file})", arms.join(" and ")));
        lines.push(String::new());
        lines.push(format!(
            "Result: {}. Full size: {}.",
            outcome(pair),
            originals.join(", ")
        ));
        lines.push(String::new());
    }
    let report = out.join("report.md");
    fs::write(&report, format!("{}\n", lines.join("\n")))?;
    Ok(Pictures {
        result,
        pictures: written
            .iter()
            .map(|(brief, file, bytes)| {
                serde_json::json!({ "brief": brief, "file": file, "bytes": bytes })
            })
            .collect(),
        screens: written.len() * arms.len() * 2,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAIL: &str = ". The gallery names the arms, so it would unblind the judges. Finish judging, run score, then run the gallery.";

    #[test]
    fn the_unfinished_message_concatenates_like_upstream() {
        assert_eq!(
            unfinished(0, 1),
            format!("Judging is not finished: 1 is void{TAIL}")
        );
        assert_eq!(
            unfinished(1, 0),
            format!("Judging is not finished: 1 verdict is missing{TAIL}")
        );
        assert_eq!(
            unfinished(2, 1),
            format!("Judging is not finished: 2 verdicts are missing and 1 is void{TAIL}")
        );
        assert_eq!(
            unfinished(1, 2),
            format!("Judging is not finished: 1 verdict is missing and 2 are void{TAIL}")
        );
    }

    #[test]
    fn the_work_folder_is_fresh_and_removed_on_drop() {
        let first = WorkDir(fresh_work_dir().expect("work"));
        let path = first.path().to_path_buf();
        assert!(path.is_dir());
        let second = WorkDir(fresh_work_dir().expect("work"));
        assert_ne!(path, second.path());
        drop(second);
        drop(first);
        assert!(!path.exists());
    }

    #[test]
    fn a_screen_copy_that_fails_is_reported() {
        let dir = tempfile::tempdir().expect("dir");
        let source = dir.path().join("phone.png");
        fs::write(&source, b"png").expect("source");
        let target = dir.path().join("target");
        fs::create_dir(&target).expect("target");
        assert!(copy_screen(&source, &target).is_err());
    }
}
