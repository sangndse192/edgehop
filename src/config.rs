use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};

use crate::controller::Side;

pub const DEFAULT_PORT: u16 = 24820;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Address of the Linux agent, `host:port`.
    pub agent: String,
    /// Where the Linux screen sits relative to the Mac.
    #[serde(default = "default_side")]
    pub side: Side,
    #[serde(default = "one")]
    pub pointer_speed: f64,
    #[serde(default = "one")]
    pub scroll_speed: f64,
    /// How far the pointer must push against the edge before crossing, in points.
    #[serde(default = "default_resistance")]
    pub edge_resistance: f64,
    /// Share copied text, images and files when input changes machines.
    #[serde(default = "yes")]
    pub clipboard: bool,
}

impl Config {
    /// The clipboard service listens one port above the agent.
    pub fn clipboard_addr(&self) -> Result<String> {
        let (host, port) = self.agent.rsplit_once(':').context("agent must be host:port")?;
        let port = port.parse::<u16>().ok().and_then(|p| p.checked_add(1)).context("invalid agent port")?;
        Ok(format!("{host}:{port}"))
    }
}

fn yes() -> bool {
    true
}

fn default_side() -> Side {
    Side::Right
}
fn one() -> f64 {
    1.0
}
fn default_resistance() -> f64 {
    40.0
}

pub fn dir() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config/edgehop"))
}

/// Where received files are kept until they are pasted.
pub fn inbox() -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    Ok(home.join(if cfg!(target_os = "macos") { "Library/Caches/com.sangnguyen.edgehop" } else { ".cache/edgehop" }))
}

pub fn load(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse(&text).with_context(|| format!("in {}", path.display()))
}

fn parse(text: &str) -> Result<Config> {
    let c: Config = toml::from_str(text)?;
    for (name, v) in [("pointer_speed", c.pointer_speed), ("scroll_speed", c.scroll_speed)] {
        if !(0.05..=20.0).contains(&v) {
            bail!("{name} must be between 0.05 and 20");
        }
    }
    if !(0.0..=2000.0).contains(&c.edge_resistance) {
        bail!("edge_resistance must be between 0 and 2000");
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let c = parse("agent = \"h:1\"").unwrap();
        assert_eq!((c.side, c.edge_resistance, c.clipboard), (Side::Right, 40.0, true));
        assert_eq!(c.clipboard_addr().unwrap(), "h:2");
        assert!(parse("agent = \"h:65535\"").unwrap().clipboard_addr().is_err());
        assert_eq!(parse("agent = \"h:1\"\nside = \"left\"").unwrap().side, Side::Left);
        assert!(parse("agent = \"h:1\"\npointer_speed = 0.0").is_err());
        assert!(parse("agent = \"h:1\"\ntypo = 1").is_err());
    }
}
