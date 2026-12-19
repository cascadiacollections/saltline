//! Offline bug reports for shake-to-report.
//!
//! Same rules as the crash report (`crash.rs`): plain ASCII, no player
//! name or account, "Nothing was sent anywhere", and a GitHub issues URL
//! the player may open themselves. Nothing here opens a socket. The
//! adapter copies the text or asks the operating system to open a URL;
//! the game itself stays offline.
//!
//! Engine-free, so the format and the URL builder are unit-tested without
//! Godot.

use std::fmt::Write as _;

use salt_line_sim::replay::encode_log;
use salt_line_sim::run::format_seed;

use crate::crash::{Context, RunContext};

/// Where a player files the report. The same tracker the crash screen names.
pub const ISSUES: &str = "https://github.com/cascadiacollections/saltline/issues";
/// New-issue form. Query fields are filled by [`github_issue`].
pub const ISSUES_NEW: &str = "https://github.com/cascadiacollections/saltline/issues/new";
/// Viewport capture, overwritten each time so disk use stays one PNG.
pub const SCREENSHOT_PATH: &str = "user://bug_report.png";
/// Conservative cap for a prefilled issue URL. Longer reports are copied
/// and the blank form is opened with a note to paste.
pub const SAFE_URL_LEN: usize = 1800;

/// Host facts the adapter read once at launch. No player name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostInfo {
    pub os: String,
    pub arch: String,
    pub os_version: String,
    pub model: String,
}

/// Everything a bug report says.
#[derive(Clone, Debug)]
pub struct Report<'a> {
    pub version: &'a str,
    pub host: &'a HostInfo,
    pub mode: &'a str,
    pub context: Option<&'a Context>,
}

/// The report as text. Plain ASCII lines, as the crash report is.
pub fn format_report(r: &Report) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "SALT LINE BUG REPORT");
    let _ = writeln!(s, "Paste this into a bug report: {ISSUES}");
    let _ = writeln!(s, "Nothing was sent anywhere.");
    let _ = writeln!(s);
    let _ = writeln!(s, "version: {}", r.version);
    let os = if r.host.os.is_empty() {
        "?"
    } else {
        r.host.os.as_str()
    };
    let arch = if r.host.arch.is_empty() {
        "?"
    } else {
        r.host.arch.as_str()
    };
    let _ = writeln!(s, "platform: {os} {arch}");
    if !r.host.os_version.is_empty() {
        let _ = writeln!(s, "os: {}", ascii_line(&r.host.os_version));
    }
    if !r.host.model.is_empty() {
        let _ = writeln!(s, "device: {}", ascii_line(&r.host.model));
    }
    let _ = writeln!(s, "mode: {}", if r.mode.is_empty() { "?" } else { r.mode });
    match r.context.and_then(|c| c.run.as_ref()) {
        Some(run) => write_run(&mut s, run),
        None => {
            let _ = writeln!(s, "run: none");
        }
    }
    let _ = writeln!(s, "screenshot: {SCREENSHOT_PATH}");
    s
}

fn write_run(s: &mut String, run: &RunContext) {
    let _ = writeln!(s, "seed: {}", format_seed(run.seed));
    let _ = writeln!(s, "width: {}", run.width);
    if run.wind_bias != 0 {
        let _ = writeln!(s, "wind: {:+}", run.wind_bias);
    }
    let _ = writeln!(
        s,
        "screen: {} (index {})",
        run.screen_index + 1,
        run.screen_index
    );
    let _ = writeln!(
        s,
        "aim: angle {} power {}",
        run.angle_ticks, run.power_ticks
    );
    if run.resumed {
        let _ = writeln!(s, "resumed: yes");
    }
    let _ = writeln!(s, "log: {}", run.log.len());
    let text = encode_log(&run.log);
    let tokens: Vec<&str> = text.split(' ').collect();
    for chunk in tokens.chunks(10) {
        let _ = writeln!(s, "  {}", chunk.join(" "));
    }
}

/// Drop anything a clipboard or the 3x5 font cannot carry.
fn ascii_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// How to open a GitHub issue for `report`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueOpen {
    /// The URL is short enough to prefill title and body.
    Prefill { url: String },
    /// Too long for a safe URL: copy `report`, then open `url` (a short
    /// note asking the player to paste).
    CopyThenOpen { url: String, report: String },
}

/// Build the GitHub new-issue URL, or the copy-and-paste fallback.
pub fn github_issue(report: &str) -> IssueOpen {
    let title = "Salt Line bug report";
    let url = format!(
        "{ISSUES_NEW}?title={}&body={}",
        percent_encode(title),
        percent_encode(report)
    );
    if url.len() <= SAFE_URL_LEN {
        IssueOpen::Prefill { url }
    } else {
        let note = "The report was copied to the clipboard. Please paste it here.";
        let url = format!(
            "{ISSUES_NEW}?title={}&body={}",
            percent_encode(title),
            percent_encode(note)
        );
        IssueOpen::CopyThenOpen {
            url,
            report: report.to_string(),
        }
    }
}

/// RFC 3986 unreserved characters stay; everything else is `%HH`.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use salt_line_sim::run::LoggedShot;

    fn host() -> HostInfo {
        HostInfo {
            os: "linux".into(),
            arch: "x86_64".into(),
            os_version: "Linux 6.12".into(),
            model: "test-device".into(),
        }
    }

    fn shot(screen_index: u32, angle_ticks: i32, power_ticks: i32) -> LoggedShot {
        LoggedShot {
            screen_index,
            angle_ticks,
            power_ticks,
            fuse_tenths: 120,
            emplacement_offset: 0,
        }
    }

    #[test]
    fn the_report_matches_the_crash_style_and_stays_ascii() {
        let ctx = Context {
            mode: "Playing",
            run: Some(RunContext {
                seed: 20260907,
                width: 320,
                wind_bias: 0,
                screen_index: 3,
                angle_ticks: 875,
                power_ticks: 640,
                log: vec![shot(0, 900, 600), shot(3, 875, 640)],
                resumed: false,
            }),
        };
        let host = host();
        let text = format_report(&Report {
            version: "0.2.0",
            host: &host,
            mode: "Playing",
            context: Some(&ctx),
        });
        assert!(text.starts_with("SALT LINE BUG REPORT\n"), "{text}");
        assert!(text.contains("Nothing was sent anywhere.\n"), "{text}");
        assert!(text.contains("version: 0.2.0\n"), "{text}");
        assert!(text.contains("platform: linux x86_64\n"), "{text}");
        assert!(text.contains("os: Linux 6.12\n"), "{text}");
        assert!(text.contains("device: test-device\n"), "{text}");
        assert!(text.contains("mode: Playing\n"), "{text}");
        assert!(text.contains("seed: 20260907\n"), "{text}");
        assert!(text.contains("screen: 4 (index 3)\n"), "{text}");
        assert!(text.contains("aim: angle 875 power 640\n"), "{text}");
        assert!(
            text.contains(&format!("screenshot: {SCREENSHOT_PATH}\n")),
            "{text}"
        );
        assert!(text.is_ascii(), "{text}");
        assert!(!text.contains("someone"), "{text}");
    }

    #[test]
    fn a_menu_report_has_no_run() {
        let ctx = Context {
            mode: "Title",
            run: None,
        };
        let host = host();
        let text = format_report(&Report {
            version: "0.2.0",
            host: &host,
            mode: "Title",
            context: Some(&ctx),
        });
        assert!(text.contains("mode: Title\nrun: none\n"), "{text}");
    }

    #[test]
    fn percent_encode_escapes_spaces_and_newlines() {
        assert_eq!(percent_encode("a b\nc"), "a%20b%0Ac");
        assert_eq!(percent_encode("safe-_.~"), "safe-_.~");
    }

    #[test]
    fn a_short_report_prefills_the_issue_url() {
        match github_issue("short report") {
            IssueOpen::Prefill { url } => {
                assert!(url.starts_with(ISSUES_NEW), "{url}");
                assert!(url.contains("title="), "{url}");
                assert!(url.contains("body=short%20report"), "{url}");
                assert!(url.len() <= SAFE_URL_LEN, "{}", url.len());
            }
            other => panic!("expected prefill, got {other:?}"),
        }
    }

    #[test]
    fn a_long_report_asks_to_copy_and_paste() {
        let report = "x".repeat(SAFE_URL_LEN);
        match github_issue(&report) {
            IssueOpen::CopyThenOpen {
                url,
                report: copied,
            } => {
                assert_eq!(copied, report);
                assert!(url.starts_with(ISSUES_NEW), "{url}");
                assert!(url.contains("clipboard"), "{url}");
                assert!(url.len() <= SAFE_URL_LEN, "{}", url.len());
                assert!(!url.contains(&"x".repeat(40)), "{url}");
            }
            other => panic!("expected copy-then-open, got {other:?}"),
        }
    }
}
