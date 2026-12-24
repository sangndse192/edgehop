//! The desktop clipboard, reached through X11. GNOME gives Wayland programs no way to use the
//! clipboard without a focused window, but it keeps the X11 clipboard in step with Wayland apps.

use anyhow::{Context, Result, ensure};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

use crate::clipboard::{Board, Content, MAX_SIZE, prefer_image};

const PNG: &str = "image/png";
/// Password managers offer this type next to a copied secret.
const SECRET: &str = "x-kde-passwordManagerHint";

pub struct Xclip;

/// xclip waits forever for a display or a clipboard owner that does not answer, so its time is limited.
fn xclip(args: &[&str]) -> Command {
    let mut cmd = Command::new("timeout");
    cmd.args(["10", "xclip", "-selection", "clipboard"]).args(args);
    cmd
}

/// Returns the clipboard converted to `target`, or `None` if it cannot be.
fn read(target: &str) -> Result<Option<Vec<u8>>> {
    let mut child = xclip(&["-out", "-target", target])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting xclip")?;
    let mut data = Vec::new();
    // One byte over the limit is enough for the caller to see that it is too large.
    child.stdout.take().context("no stdout")?.take(MAX_SIZE as u64 + 1).read_to_end(&mut data)?;
    Ok(child.wait()?.success().then_some(data))
}

impl Board for Xclip {
    fn get(&self) -> Result<Option<Content>> {
        let Some(targets) = read("TARGETS")? else { return Ok(None) };
        let targets = String::from_utf8_lossy(&targets);
        let has = |t: &str| targets.lines().any(|l| l == t);
        if has(SECRET) {
            return Ok(None);
        }
        let text = if has("UTF8_STRING") { read("UTF8_STRING")? } else { None };
        let text = text.and_then(|t| String::from_utf8(t).ok()).filter(|t| !t.is_empty());
        if has(PNG)
            && text.as_deref().is_none_or(prefer_image)
            && let Some(png) = read(PNG)?.filter(|p| !p.is_empty())
        {
            return Ok(Some(Content::Png(png)));
        }
        Ok(text.map(Content::Text))
    }

    fn set(&self, content: &Content) -> Result<()> {
        let target = if matches!(content, Content::Png(_)) { PNG } else { "UTF8_STRING" };
        let mut child = xclip(&["-in", "-target", target])
            .stdin(Stdio::piped())
            // xclip stays in the background to serve the data and must not hold on to our output.
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("starting xclip")?;
        child.stdin.take().context("no stdin")?.write_all(content.bytes())?;
        let status = child.wait()?;
        ensure!(status.success(), "xclip failed ({status}); is a desktop session running?");
        Ok(())
    }
}
